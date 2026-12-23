//! One durable local copy per enrolled service. Publication precedes eviction.
//! Each record pins the complete volume set, independent of the Borg cache.
use crate::{
    archive::Manifest,
    incus_backend::IncusCli,
    journal::{Journal, Phase, SnapshotIntent},
    lifecycle::{storage, Result},
    local::{BackupSource, Recovery},
    snapshot::SnapshotBackend,
    staging::backing_snapshot,
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const ROOT: &str = "/var/lib/incus-backup/rolling";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    pub manifest: Manifest,
    pub journal: Journal,
    pub recovery: Recovery,
    pub archive_id: String,
}

fn path(name: &str, point: &str) -> Result<PathBuf> {
    if !crate::local::rolling_point(point)
        || name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        return Err("invalid local capture identity".into());
    }
    Ok(Path::new(ROOT).join(name).join(point))
}
pub fn pin(name: &str, point: &str) -> Result<File> {
    let file = File::open(path(name, point)?)?;
    FileExt::lock_shared(&file)?;
    Ok(file)
}
pub fn read(name: &str, point: &str) -> Result<Record> {
    let record = load(name, point)?;
    if !record.journal.committed()? {
        return Err("retained point is not committed".into());
    }
    Ok(record)
}

fn load(name: &str, point: &str) -> Result<Record> {
    let record: Record = serde_json::from_reader(File::open(path(name, point)?)?)?;
    let j = &record.journal;
    j.validate()?;
    record.manifest.validate(j, &record.manifest.host)?;
    if j.instance != name
        || j.recovery_point != point
        || j.binding.is_none()
        || j.phase != Phase::Cleaned
        || !crate::recovery::fingerprint(&record.archive_id)
        || record.recovery.project != j.project
        || record.recovery.backup.as_deref() != Some(point)
        || record.recovery.point != point
        || record.recovery.instance != name
        || record.recovery.source.uuid != j.instance_id
        || record.recovery.source.image != record.manifest.recovery_metadata.root_image
    {
        return Err("invalid retained capture record".into());
    }
    Ok(record)
}
impl Record {
    pub fn check(&self) -> Result<u64> {
        let mut used = 0;
        for v in &self.journal.snapshots {
            let (dataset, guid) = backing_snapshot(&self.journal, v)?;
            if !self
                .manifest
                .volumes
                .iter()
                .any(|m| m.source == v.volume && m.dataset == dataset && m.snapshot_guid == guid)
            {
                return Err("retained snapshot identity changed".into());
            }
            used += crate::local::zfs("used", &format!("{dataset}@snapshot-{}", v.snapshot))?
                .parse::<u64>()?;
        }
        Ok(used)
    }
}

pub fn publish(j: &Journal, manifest: &Manifest) -> Result<()> {
    let binding = j.binding.as_ref().ok_or("missing capture binding")?;
    let archive = format!(
        "{}--prod--{}--{}",
        manifest.host, j.instance, j.recovery_point
    );
    let (_, archive_id) = crate::archive::verification_baseline(&binding.repository_id, &archive)
        .ok_or("missing authenticated verification receipt for retained point")?;
    let instance = crate::incus_api::query(&format!("/1.0/instances/{}?project=prod", j.instance))?;
    let source = BackupSource::read(&instance)?;
    if source.uuid != j.instance_id
        || source.revision != binding.revision
        || source.image != binding.image
    {
        return Err("deployment changed before snapshot retention".into());
    }
    let recovery = Recovery {
        schema: 1,
        project: j.project.clone(),
        instance: j.instance.clone(),
        point: j.recovery_point.clone(),
        source,
        volumes: storage::read("prod", &j.instance, &instance)?,
        backup: Some(j.recovery_point.clone()),
    };
    let record = Record {
        journal: j.clone(),
        manifest: manifest.clone(),
        recovery,
        archive_id,
    };
    let used = record.check()?;
    let file = path(&j.instance, &j.recovery_point)?;
    let dir = file.parent().unwrap();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if file.try_exists()? {
        if load(&j.instance, &j.recovery_point)? != record {
            return Err("conflicting local point".into());
        }
    } else {
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        let mut out = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        serde_json::to_writer(&mut out, &record)?;
        out.sync_all()?;
        fs::rename(tmp, &file)?;
        for parent in dir.ancestors().take(3) {
            File::open(parent)?.sync_all()?;
        }
    }
    println!(
        "Retained local ZFS set {} ({} exclusive bytes)",
        j.recovery_point, used
    );
    Ok(())
}

// Only a completed successor may evict its predecessor. Old records are
// retryable cleanup intents even if one volume has already been removed.
pub fn evict(j: &Journal) -> Result<()> {
    let current = read(&j.instance, &j.recovery_point)?;
    if current.journal != *j {
        return Err("successor journal changed before eviction".into());
    }
    current.check()?;
    let dir = Path::new(ROOT).join(&j.instance);
    let backend = IncusCli::production_local();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let point = entry
            .file_name()
            .into_string()
            .map_err(|_| "invalid capture filename")?;
        if !crate::local::rolling_point(&point) || point == j.recovery_point {
            continue;
        }
        let guard = File::open(entry.path())?;
        if let Err(e) = FileExt::try_lock_exclusive(&guard) {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                continue;
            }
            return Err(e.into());
        }
        let prior = read(&j.instance, &point)?;
        let old = &prior.journal;
        if old.instance_id != j.instance_id
            || old
                .binding
                .as_ref()
                .map(|b| (&b.service_id, &b.repository_id))
                != j.binding
                    .as_ref()
                    .map(|b| (&b.service_id, &b.repository_id))
        {
            continue;
        }
        let timestamp = |point: &str| {
            point
                .strip_prefix("backup-guests-")
                .and_then(|s| s.split_once('-'))
                .and_then(|(n, _)| n.parse::<u128>().ok())
        };
        if timestamp(&point) >= timestamp(&j.recovery_point) {
            return Err("clock did not advance, preserving both recovery points".into());
        }
        let mut remove = Vec::new();
        for original in &old.snapshots {
            let expected = prior
                .manifest
                .volumes
                .iter()
                .find(|m| m.source == original.volume && m.pool == original.pool)
                .ok_or("missing prior snapshot identity")?;
            let mut v = original.clone();
            if !backend.snapshot_exists("prod", &v)? {
                // Promotion moves the previous rolling point with its volume.
                // Only follow real shutdown origins, never a matching suffix alone.
                if !locate_previous(&backend, old, &mut v, &expected.dataset)? {
                    continue;
                }
            }
            let (dataset, guid) = backing_snapshot(old, &v)?;
            if (v.volume == original.volume && dataset != expected.dataset)
                || expected.snapshot_guid != guid
            {
                return Err("previous local snapshot identity changed".into());
            }
            let z = format!("{dataset}@snapshot-{}", v.snapshot);
            if crate::local::zfs("clones", &z)? != "-"
                || crate::local::zfs("userrefs", &z)? != "0"
                || crate::local::zfs("defer_destroy", &z)? != "off"
            {
                return Err(format!("ZFS dependency protects {point}").into());
            }
            remove.push(v);
        }
        for v in remove {
            backend.delete_snapshot("prod", &v)?;
        }
        fs::remove_file(entry.path())?;
        File::open(entry.path().parent().unwrap())?.sync_all()?;
    }
    Ok(())
}

fn locate_previous(
    backend: &IncusCli,
    old: &Journal,
    v: &mut SnapshotIntent,
    expected: &str,
) -> Result<bool> {
    let role = v
        .volume
        .strip_prefix(&format!("{}-", old.instance))
        .filter(|r| matches!(*r, "persist" | "persist-data"))
        .ok_or("unknown prior volume role")?;
    let prefix = format!(
        "{}-{role}-retained-",
        crate::local::retention_prefix(&old.instance)
    );
    let base = expected
        .strip_suffix(&format!("/custom/prod_{}", v.volume))
        .ok_or("prior volume path changed")?;
    let current = storage::dataset("prod", &v.pool, &v.volume)?;
    if current != expected {
        return Err("prior pool changed".into());
    }
    storage::find_trial_ancestor(
        current,
        &format!("{base}/custom/prod_{prefix}"),
        |id| {
            v.volume = format!("{prefix}{id}");
            Ok(backend.snapshot_exists("prod", v)?)
        },
        |d| Ok(crate::local::zfs("origin", d)?),
    )
}
