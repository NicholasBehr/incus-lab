use crate::archive::{Manifest, ManifestVolume, RecoveryMetadata};
use crate::incus_backend::IncusCli;
use crate::journal::{Journal, Phase, SnapshotIntent};
use crate::snapshot::SnapshotBackend;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

fn command(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|error| format!("execute {program}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

fn single_line(program: &str, args: &[&str]) -> Result<String, String> {
    let value = command(program, args)?;
    let value = value.trim();
    if value.is_empty() || value.lines().count() != 1 {
        return Err(format!("unexpected {program} output"));
    }
    Ok(value.into())
}

fn plain_directory(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.file_type().is_dir() {
        return Err(format!("not a plain directory: {}", path.display()));
    }
    Ok(())
}

fn remove_file_if_present(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok() {
        fs::remove_file(path).map_err(|error| format!("remove {}: {error}", path.display()))?;
    }
    Ok(())
}

fn remove_stage_tree(root: &Path) -> Result<(), String> {
    for path in [root, &root.join("config"), &root.join("volumes")] {
        if path.exists() {
            plain_directory(path)?;
            if mount_source(path)?.is_some() {
                return Err(format!("unexpected staging mount: {}", path.display()));
            }
        }
    }
    let config = root.join("config");
    for file in [
        "instance.yaml",
        "expanded.yaml",
        "volumes.json",
        "instance.json",
    ] {
        remove_file_if_present(&config.join(file))?;
    }
    if config.exists() {
        fs::remove_dir(&config).map_err(|error| format!("remove config directory: {error}"))?;
    }
    remove_file_if_present(&root.join("manifest.json"))?;
    let volumes = root.join("volumes");
    for name in ["persist", "persist-data"] {
        let target = volumes.join(name);
        if target.exists() {
            plain_directory(&target)?;
            if mount_source(&target)?.is_some() {
                return Err(format!(
                    "staging volume is still mounted: {}",
                    target.display()
                ));
            }
            fs::remove_dir(&target).map_err(|error| format!("remove volume stage: {error}"))?;
        }
    }
    if volumes.exists() {
        fs::remove_dir(&volumes).map_err(|error| format!("remove volume directory: {error}"))?;
    }
    fs::remove_dir(root).map_err(|error| format!("remove stage directory: {error}"))
}

fn mount_source(path: &Path) -> Result<Option<String>, String> {
    let output = Command::new("findmnt")
        .args(["-n", "-o", "SOURCE", "--mountpoint"])
        .arg(path)
        .output()
        .map_err(|error| format!("execute findmnt: {error}"))?;
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(format!(
            "findmnt failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let source = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    Ok(Some(source.trim().into()))
}

fn role(
    journal: &Journal,
    intent: &SnapshotIntent,
) -> Result<(&'static str, &'static str), String> {
    if intent.volume == format!("{}-persist", journal.instance) {
        Ok(("persist", "/persist"))
    } else if intent.volume == format!("{}-persist-data", journal.instance) {
        Ok(("persist-data", "/persist-data"))
    } else {
        Err("volume is outside service contract".into())
    }
}

pub fn backing_snapshot(
    journal: &Journal,
    intent: &SnapshotIntent,
) -> Result<(String, String), String> {
    let mount = PathBuf::from(format!(
        "/var/lib/incus/storage-pools/{}/custom/{}_{}",
        intent.pool, journal.project, intent.volume
    ));
    plain_directory(&mount)?;
    let pool_path = format!("/1.0/storage-pools/{}", intent.pool);
    let pool_raw = command("incus", &["--force-local", "query", &pool_path])?;
    let pool: Value = serde_json::from_str(&pool_raw).map_err(|error| error.to_string())?;
    let pool = pool.get("metadata").unwrap_or(&pool);
    if pool.get("name").and_then(Value::as_str) != Some(intent.pool.as_str())
        || pool.get("driver").and_then(Value::as_str) != Some("zfs")
    {
        return Err("Incus storage pool identity changed".into());
    }
    let config = pool
        .get("config")
        .and_then(Value::as_object)
        .ok_or("Incus pool configuration unavailable")?;
    let base = config
        .get("zfs.pool_name")
        .and_then(Value::as_str)
        .or_else(|| config.get("source").and_then(Value::as_str))
        .ok_or("Incus ZFS pool dataset unavailable")?;
    if base.is_empty()
        || !base.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
    {
        return Err("unsafe Incus ZFS pool dataset".into());
    }
    let dataset = format!("{base}/custom/{}_{}", journal.project, intent.volume);
    if single_line(
        "zfs",
        &["list", "-H", "-t", "filesystem", "-o", "name", &dataset],
    )? != dataset
    {
        return Err("ZFS dataset differs from Incus mount".into());
    }
    if let Some(source) = mount_source(&mount)? {
        if source != dataset {
            return Err("mounted Incus volume has a different ZFS dataset".into());
        }
    }
    let snapshot = format!("{dataset}@snapshot-{}", intent.snapshot);
    if single_line(
        "zfs",
        &["list", "-H", "-t", "snapshot", "-o", "name", &snapshot],
    )? != snapshot
    {
        return Err("ZFS snapshot differs from recovery point".into());
    }
    let guid = single_line("zfs", &["get", "-H", "-o", "value", "guid", &snapshot])?;
    if !guid.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid ZFS snapshot GUID".into());
    }
    Ok((dataset, guid))
}

pub struct Stage {
    root: PathBuf,
    mounted: Vec<PathBuf>,
}

impl Stage {
    /// A process can die after committing its journal but before unmounting.
    /// Only remove mounts belonging to the remotely verified recovery point.
    pub fn cleanup_committed(
        root: &Path,
        journal: &Journal,
        manifest: &Manifest,
    ) -> Result<(), String> {
        if !root.try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        plain_directory(root)?;
        let stored = root.join("manifest.json");
        if stored.exists() {
            let staged: Manifest =
                serde_json::from_slice(&fs::read(stored).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            staged.validate(journal, &manifest.host)?;
        }
        for volume in &manifest.volumes {
            let target = root.join(&volume.archive_path);
            if let Some(source) = mount_source(&target)? {
                if source != format!("{}@snapshot-{}", volume.dataset, volume.snapshot) {
                    return Err(format!("unexpected committed staging mount: {source}"));
                }
                command("umount", &[target.to_str().ok_or("invalid stage path")?])?;
            }
        }
        remove_stage_tree(root)
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Reconstruct a private stage from the journal. A stale stage is removed
    /// only when each live mount is the exact snapshot recorded by the journal.
    pub fn prepare(journal: &Journal, host: &str, root: &Path) -> Result<Self, String> {
        journal.validate()?;
        if !matches!(journal.phase, Phase::Snapshotted | Phase::Resumed)
            || journal.project != "prod"
            || host.is_empty()
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err("invalid recovery point for staging".into());
        }
        let incus = IncusCli::production_local();
        let current = incus.instance(&journal.project, &journal.instance)?;
        if current.id != journal.instance_id
            || current.kind != journal.instance_kind
            || current.ephemeral
        {
            return Err("instance identity changed before staging".into());
        }
        let mut resolved = Vec::new();
        for intent in &journal.snapshots {
            if !incus.volume_attached(&journal.project, &journal.instance, intent)? {
                return Err(format!(
                    "{} attachment changed before staging",
                    intent.volume
                ));
            }
            let (name, mount) = role(journal, intent)?;
            let (dataset, guid) = backing_snapshot(journal, intent)?;
            let snapshot = format!("{dataset}@snapshot-{}", intent.snapshot);
            resolved.push((intent, name, mount, dataset, guid, snapshot));
        }
        if root.exists() {
            plain_directory(root)?;
            if fs::metadata(root)
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o077
                != 0
            {
                return Err("stale staging directory is not private".into());
            }
            for (_, name, _, _, _, snapshot) in resolved.iter().rev() {
                let target = root.join("volumes").join(name);
                if target.exists() {
                    plain_directory(&target)?;
                    if let Some(source) = mount_source(&target)? {
                        if source != *snapshot {
                            return Err(format!("unexpected staging mount: {source}"));
                        }
                        command("umount", &[target.to_str().ok_or("invalid mount path")?])?;
                    }
                }
            }
            remove_stage_tree(root)?;
        }
        DirBuilder::new()
            .mode(0o700)
            .create(root)
            .map_err(|error| format!("create stage: {error}"))?;
        let mut stage = Self {
            root: root.into(),
            mounted: Vec::new(),
        };
        fs::create_dir(root.join("config")).map_err(|error| error.to_string())?;
        fs::create_dir(root.join("volumes")).map_err(|error| error.to_string())?;
        let mut volumes = Vec::new();
        let mut volume_metadata = Vec::<Value>::new();
        let mut volume_properties = BTreeMap::new();
        let mut capture_timestamp_unix = u64::MAX;
        for (intent, name, mount, dataset, guid, snapshot) in resolved {
            capture_timestamp_unix = capture_timestamp_unix.min(
                single_line("zfs", &["get", "-Hp", "-o", "value", "creation", &snapshot])?
                    .parse::<u64>()
                    .map_err(|e| e.to_string())?,
            );
            let target = root.join("volumes").join(name);
            fs::create_dir(&target).map_err(|error| error.to_string())?;
            command(
                "mount",
                &[
                    "-t",
                    "zfs",
                    "-o",
                    "ro",
                    &snapshot,
                    target.to_str().ok_or("invalid mount path")?,
                ],
            )?;
            stage.mounted.push(target.clone());
            if mount_source(&target)?.as_deref() != Some(snapshot.as_str())
                || !single_line(
                    "findmnt",
                    &[
                        "-n",
                        "-o",
                        "OPTIONS",
                        "--mountpoint",
                        target.to_str().unwrap(),
                    ],
                )?
                .split(',')
                .any(|option| option == "ro")
            {
                return Err("staging mount is not the expected read-only snapshot".into());
            }
            let path = format!(
                "/1.0/storage-pools/{}/volumes/custom/{}?project={}",
                intent.pool, intent.volume, journal.project
            );
            let raw = command("incus", &["--force-local", "query", &path])?;
            let details: Value = serde_json::from_str(&raw).map_err(|error| error.to_string())?;
            let payload = details.get("metadata").unwrap_or(&details);
            let properties: BTreeMap<String, String> =
                serde_json::from_value(payload["config"].clone())
                    .map_err(|error| error.to_string())?;
            volume_properties.insert(intent.volume.clone(), properties);
            volume_metadata.push(details);
            volumes.push(ManifestVolume {
                pool: intent.pool.clone(),
                source: intent.volume.clone(),
                mount: mount.into(),
                dataset,
                snapshot: intent.snapshot.clone(),
                snapshot_guid: guid,
                archive_path: format!("volumes/{name}"),
            });
        }
        #[derive(serde::Deserialize)]
        struct RecoveryInstance {
            expanded_config: BTreeMap<String, String>,
            expanded_devices: BTreeMap<String, BTreeMap<String, String>>,
        }
        let raw = command(
            "incus",
            &[
                "--force-local",
                "query",
                &format!(
                    "/1.0/instances/{}?project={}",
                    journal.instance, journal.project
                ),
            ],
        )?;
        let details: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        fs::write(
            root.join("config/instance.json"),
            serde_json::to_vec_pretty(details.get("metadata").unwrap_or(&details))
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let instance: RecoveryInstance =
            serde_json::from_value(details.get("metadata").unwrap_or(&details).clone())
                .map_err(|e| e.to_string())?;
        let mut persistence_devices = BTreeMap::new();
        let mut external_dependencies = BTreeMap::new();
        for (name, device) in instance.expanded_devices {
            if device.get("type").map(String::as_str) != Some("disk") {
                continue;
            }
            match device.get("path").map(String::as_str) {
                Some("/persist" | "/persist-data") => {
                    persistence_devices.insert(name, device);
                }
                Some("/") => {}
                _ => {
                    external_dependencies.insert(name, device);
                }
            }
        }
        let config = instance.expanded_config;
        let root_image = config
            .get("volatile.base_image")
            .ok_or("missing root image fingerprint")?
            .clone();
        let image_archive = crate::recovery::image_archive(&root_image)?;
        let manifest = Manifest {
            schema_version: 2,
            host: host.into(),
            project: journal.project.clone(),
            instance: journal.instance.clone(),
            instance_type: journal.instance_kind.clone(),
            recovery_point: journal.recovery_point.clone(),
            original_status: journal.original_status.clone(),
            consistency: "clean-shutdown".into(),
            root_included: false,
            volumes,
            recovery_metadata: RecoveryMetadata {
                capture_timestamp_unix,
                configuration_revision: config.get("user.service.revision").cloned(),
                root_image,
                image_archive,
                image_properties: config
                    .iter()
                    .filter(|(key, _)| key.starts_with("image."))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                ownership_mapping: config
                    .iter()
                    .filter(|(key, _)| {
                        key.contains("idmap") || key.as_str() == "security.privileged"
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                persistence_devices,
                external_dependencies,
                volume_properties,
            },
        };
        manifest.validate(journal, host)?;
        let instance = &journal.instance;
        let project = &journal.project;
        fs::write(
            root.join("config/instance.yaml"),
            command(
                "incus",
                &[
                    "--force-local",
                    "config",
                    "show",
                    instance,
                    "--project",
                    project,
                ],
            )?,
        )
        .map_err(|error| error.to_string())?;
        fs::write(
            root.join("config/expanded.yaml"),
            command(
                "incus",
                &[
                    "--force-local",
                    "config",
                    "show",
                    instance,
                    "--expanded",
                    "--project",
                    project,
                ],
            )?,
        )
        .map_err(|error| error.to_string())?;
        fs::write(
            root.join("config/volumes.json"),
            serde_json::to_vec_pretty(&volume_metadata).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        fs::write(
            root.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        Ok(stage)
    }

    pub fn close(mut self) -> Result<(), String> {
        self.unmount()?;
        remove_stage_tree(&self.root)
    }

    fn unmount(&mut self) -> Result<(), String> {
        while let Some(target) = self.mounted.last() {
            command("umount", &[target.to_str().ok_or("invalid mount path")?])?;
            self.mounted.pop();
        }
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = self.unmount();
    }
}
