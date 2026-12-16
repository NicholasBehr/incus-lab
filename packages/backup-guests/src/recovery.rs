//! Recovery catalog and separately retained, immutable Incus build images.
//! Image archives are outside the per-service retention namespace. Keeping an
//! unreferenced image is preferable to invalidating a retained recovery point.
use crate::archive::{BorgClient, Manifest};
use crate::journal::{Journal, Phase, SnapshotIntent};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImageRecord {
    pub schema_version: u32,
    pub fingerprint: String,
    pub instance_type: String,
    pub properties: BTreeMap<String, String>,
    /// Metadata first, optional split root second: Incus hashes this byte stream.
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryPoint {
    pub archive: String,
    pub manifest: Manifest,
    pub image_retained: bool,
}

pub struct PrivateDirectory(pub PathBuf);
impl PrivateDirectory {
    pub fn new(prefix: &str) -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let path = Path::new("/var/tmp").join(format!("{prefix}-{}-{nonce}", std::process::id()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}
impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub fn image_archive(value: &str) -> Result<String, String> {
    if !fingerprint(value) {
        return Err("invalid root image fingerprint".into());
    }
    Ok(format!("incus-image--sha256-{value}"))
}
fn check_files(files: &[String]) -> Result<(), String> {
    if !(1..=2).contains(&files.len())
        || ![
            "image",
            "image.tar",
            "image.tar.gz",
            "image.tar.xz",
            "image.tar.zst",
            "image.tar.bz2",
        ]
        .contains(&files[0].as_str())
        || files.len() == 2
            && !["image.root", "image.rootfs", "image.rootfs.qcow2"].contains(&files[1].as_str())
    {
        return Err("unexpected Incus image export file set".into());
    }
    Ok(())
}
fn check_record(record: &ImageRecord, expected: &str) -> Result<(), String> {
    if record.schema_version != 1
        || record.fingerprint != expected
        || !fingerprint(expected)
        || !matches!(
            record.instance_type.as_str(),
            "container" | "virtual-machine"
        )
    {
        return Err("retained image identity mismatch".into());
    }
    check_files(&record.files)
}
/// Hash without loading the image/rootfs into memory.
pub fn check_image_files(directory: &Path, record: &ImageRecord) -> Result<(), String> {
    check_record(record, &record.fingerprint)?;
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        let mut input = child.stdin.take().ok_or("missing hash input")?;
        for name in &record.files {
            let path = directory.join(name);
            if !fs::symlink_metadata(&path)
                .map_err(|e| e.to_string())?
                .is_file()
            {
                return Err("image export is not a regular file".into());
            }
            io::copy(
                &mut File::open(path).map_err(|e| e.to_string())?,
                &mut input,
            )
            .map_err(|e| e.to_string())?;
        }
        input.flush().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    result?;
    if !output.status.success()
        || String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            != Some(record.fingerprint.as_str())
    {
        return Err("exported image bytes do not match the recorded Incus fingerprint".into());
    }
    Ok(())
}

pub fn validate_manifest(manifest: &Manifest, archive: &str) -> Result<(), String> {
    if !safe_name(&manifest.host)
        || !safe_name(&manifest.instance)
        || !safe_name(&manifest.recovery_point)
        || !manifest.recovery_point.starts_with("backup-guests-")
        || !matches!(manifest.project.as_str(), "prod" | "test")
        || !matches!(
            manifest.instance_type.as_str(),
            "container" | "virtual-machine"
        )
        || archive
            != format!(
                "{}--{}--{}--{}",
                manifest.host, manifest.project, manifest.instance, manifest.recovery_point
            )
        || !(1..=2).contains(&manifest.volumes.len())
    {
        return Err("invalid recovery archive identity".into());
    }
    let journal = Journal {
        schema_version: 1,
        project: manifest.project.clone(),
        instance: manifest.instance.clone(),
        instance_kind: manifest.instance_type.clone(),
        instance_id: "archive-validation".into(),
        original_status: manifest.original_status.clone(),
        recovery_point: manifest.recovery_point.clone(),
        snapshots: manifest
            .volumes
            .iter()
            .map(|v| SnapshotIntent {
                pool: v.pool.clone(),
                volume: v.source.clone(),
                snapshot: v.snapshot.clone(),
            })
            .collect(),
        phase: Phase::Archived,
    };
    journal.validate()?;
    manifest.validate(&journal, &manifest.host)?;
    if !manifest.volumes.iter().any(|v| v.mount == "/persist") {
        return Err("archive lacks primary persistence".into());
    }
    Ok(())
}

impl BorgClient {
    fn target(&self, archive: &str) -> Result<String, String> {
        if !safe_name(archive) {
            return Err("unsafe archive name".into());
        }
        Ok(format!("{}::{archive}", self.repository))
    }
    pub fn recovery_catalog(&self) -> Result<Vec<RecoveryPoint>, String> {
        let archives = self.repository_archives()?;
        let mut result = Vec::new();
        for archive in &archives {
            // Borg may leave committed checkpoint archives after an interrupted
            // create. They are not complete service recovery points.
            if archive.ends_with(".checkpoint")
                || archive
                    .rsplit_once(".checkpoint.")
                    .is_some_and(|(_, tail)| {
                        !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit())
                    })
                || !archive.contains("--prod--")
            {
                continue;
            }
            let manifest: Manifest = serde_json::from_slice(&self.run(
                &[
                    "extract",
                    "--stdout",
                    &self.target(archive)?,
                    "manifest.json",
                ],
                None,
            )?)
            .map_err(|e| e.to_string())?;
            validate_manifest(&manifest, archive)?;
            // Delimiters may occur inside a service name. Only authenticated
            // manifest classification decides whether this is production history.
            if manifest.project != "prod" {
                continue;
            }
            let retained = archives.contains(&manifest.recovery_metadata.image_archive);
            result.push(RecoveryPoint {
                archive: archive.clone(),
                manifest,
                image_retained: retained,
            });
        }
        result.sort_by_key(|p| {
            std::cmp::Reverse(p.manifest.recovery_metadata.capture_timestamp_unix)
        });
        Ok(result)
    }
    pub fn retained_image(&self, value: &str) -> Result<ImageRecord, String> {
        let target = self.target(&image_archive(value)?)?;
        let record: ImageRecord = serde_json::from_slice(
            &self.run(&["extract", "--stdout", &target, "image.json"], None)?,
        )
        .map_err(|e| e.to_string())?;
        check_record(&record, value)?;
        // Only plain files in a flat directory may be extracted as an image.
        let expected: BTreeSet<_> = record
            .files
            .iter()
            .map(String::as_str)
            .chain(["image.json"])
            .collect();
        let mut found = BTreeSet::new();
        for line in self
            .run(&["list", "--json-lines", &target], None)?
            .split(|b| *b == b'\n')
            .filter(|s| !s.is_empty())
        {
            let item: serde_json::Value =
                serde_json::from_slice(line).map_err(|e| e.to_string())?;
            let path = item["path"]
                .as_str()
                .ok_or("image item lacks path")?
                .to_owned();
            if item["type"] != "-"
                || item["source"].as_str().is_some_and(|s| !s.is_empty())
                || !expected.contains(path.as_str())
                || !found.insert(path)
            {
                return Err("unsafe image archive contents".into());
            }
        }
        if found.iter().map(String::as_str).collect::<BTreeSet<_>>() != expected {
            return Err("incomplete image archive".into());
        }
        Ok(record)
    }
    pub fn verify_recovery_image(&self, manifest: &Manifest) -> Result<(), String> {
        let metadata = &manifest.recovery_metadata;
        if metadata.image_archive != image_archive(&metadata.root_image)? {
            return Err("image reference mismatch".into());
        }
        self.retained_image(&metadata.root_image)?;
        self.readback(
            &self.target(&metadata.image_archive)?,
            "verifying root image archive",
        )
    }
    /// Called before committing a data archive. Existing image archives are
    /// verified and reused, including replay after an interrupted upload.
    pub fn retain_local_image(&self, project: &str, value: &str) -> Result<String, String> {
        if !matches!(project, "prod" | "test") {
            return Err("invalid image project".into());
        }
        let reference = image_archive(value)?;
        if self.repository_archives()?.contains(&reference) {
            self.retained_image(value)?;
            self.readback(
                &self.target(&reference)?,
                "verifying retained root image archive",
            )?;
            return Ok(reference);
        }
        let output = Command::new("incus")
            .args([
                "--force-local",
                "query",
                &format!("/1.0/images/{value}?project={project}"),
            ])
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "exact root image {value} unavailable; retain/import it before retrying backup"
            ));
        }
        let metadata: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
        let metadata = metadata.get("metadata").unwrap_or(&metadata);
        if metadata["fingerprint"] != value {
            return Err("local image fingerprint mismatch".into());
        }
        let directory = PrivateDirectory::new("backup-guests-image")?;
        crate::timed("exporting exact Incus root image", || {
            let output = Command::new("incus")
                .args([
                    "--force-local",
                    "--project",
                    project,
                    "image",
                    "export",
                    value,
                ])
                .arg(directory.0.join("image"))
                .output()
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "image export failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            Ok(())
        })?;
        let mut files: Vec<_> = fs::read_dir(&directory.0)
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        // Metadata precedes the split root, independent of extension sorting.
        files.sort_by_key(|name| (name.starts_with("image.root"), name.clone()));
        let record = ImageRecord {
            schema_version: 1,
            fingerprint: value.into(),
            instance_type: metadata["type"]
                .as_str()
                .ok_or("missing image type")?
                .into(),
            properties: serde_json::from_value(metadata["properties"].clone())
                .map_err(|e| e.to_string())?,
            files,
        };
        self.retain_exported_image(&directory.0, &record)?;
        Ok(reference)
    }
    /// Public for synthetic Borg round-trip tests and offline image escrow.
    pub fn retain_exported_image(
        &self,
        directory: &Path,
        record: &ImageRecord,
    ) -> Result<String, String> {
        check_image_files(directory, record)?;
        let reference = image_archive(&record.fingerprint)?;
        if !self.repository_archives()?.contains(&reference) {
            fs::write(
                directory.join("image.json"),
                serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            let target = self.target(&reference)?;
            let mut args = vec!["create", "--compression", "zstd,3", &target, "image.json"];
            args.extend(record.files.iter().map(String::as_str));
            crate::timed("uploading root image archive", || {
                self.run(&args, Some(directory))
            })?;
        }
        let archived = self.retained_image(&record.fingerprint)?;
        if archived != *record {
            return Err("existing image archive has different metadata".into());
        }
        self.readback(
            &self.target(&reference)?,
            "verifying uploaded root image archive",
        )?;
        Ok(reference)
    }
    pub fn extract_image(&self, value: &str, directory: &Path) -> Result<ImageRecord, String> {
        empty_private_directory(directory)?;
        let record = self.retained_image(value)?;
        let target = self.target(&image_archive(value)?)?;
        self.run(&["check", "--verify-data", &target], None)?;
        self.run(&["extract", "--sparse", &target], Some(directory))?;
        check_image_files(directory, &record)?;
        Ok(record)
    }
    pub fn recovery_instance(&self, point: &RecoveryPoint) -> Result<serde_json::Value, String> {
        validate_manifest(&point.manifest, &point.archive)?;
        self.verify_archive(&point.archive, &point.manifest, Path::new("/"))?;
        let target = self.target(&point.archive)?;
        let bytes = self.run(
            &["extract", "--stdout", &target, "config/instance.json"],
            None,
        )?;
        serde_json::from_slice(&bytes)
            .map_err(|e| format!("invalid structured recovery configuration: {e}"))
    }
    pub fn extract_recovery(&self, point: &RecoveryPoint, directory: &Path) -> Result<(), String> {
        self.verify_recovery_image(&point.manifest)?;
        self.extract_recovery_data(point, directory)
    }
    /// Verify/extract persistence when the caller independently validates a local
    /// exact image or an explicitly approved same-source replacement.
    pub fn extract_recovery_data(
        &self,
        point: &RecoveryPoint,
        directory: &Path,
    ) -> Result<(), String> {
        empty_private_directory(directory)?;
        validate_manifest(&point.manifest, &point.archive)?;
        self.verify_archive(&point.archive, &point.manifest, directory)?;
        let target = self.target(&point.archive)?;
        self.run(&["check", "--verify-data", &target], None)?;
        self.run(
            &["extract", "--numeric-ids", "--sparse", &target],
            Some(directory),
        )?;
        Ok(())
    }
}
fn empty_private_directory(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !m.is_dir()
        || m.permissions().mode() & 0o077 != 0
        || fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .next()
            .is_some()
    {
        return Err("extraction requires an empty private directory".into());
    }
    Ok(())
}
