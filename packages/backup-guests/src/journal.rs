use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SnapshotIntent {
    pub pool: String,
    pub volume: String,
    pub snapshot: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Prepared,
    Quiescing,
    Snapshotted,
    Resumed,
    Archived,
    Cleaned,
    Abandoning,
    Abandoned,
}

impl Phase {
    fn can_advance_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Prepared, Self::Quiescing)
                | (Self::Quiescing, Self::Snapshotted)
                | (Self::Snapshotted, Self::Resumed)
                | (Self::Snapshotted, Self::Archived)
                | (Self::Resumed, Self::Archived)
                | (Self::Archived, Self::Cleaned)
                | (Self::Prepared, Self::Abandoning)
                | (Self::Quiescing, Self::Abandoning)
                | (Self::Abandoning, Self::Abandoned)
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BackupIdentity {
    pub service_id: String,
    pub repository_id: String,
    pub revision: String,
    pub image: String,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Journal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<BackupIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    pub schema_version: u32,
    pub project: String,
    pub instance: String,
    pub instance_kind: String,
    pub instance_id: String,
    pub original_status: String,
    pub recovery_point: String,
    pub snapshots: Vec<SnapshotIntent>,
    pub phase: Phase,
}

fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

impl Journal {
    pub fn validate(&self) -> Result<(), String> {
        if self.window.as_ref().is_some_and(|w| {
            self.binding.is_none() || !crate::policy::WINDOWS.contains(&w.as_str())
        }) {
            return Err("invalid scheduled capture".into());
        }
        if let Some(b) = &self.binding {
            use crate::lifecycle::hex;
            if !hex(&b.service_id, &[32])
                || !hex(&b.repository_id, &[64])
                || !hex(&b.revision, &[40, 64])
                || !hex(&b.image, &[64])
            {
                return Err("invalid backup identity".into());
            }
        }
        if self.schema_version != 1 {
            return Err("unsupported journal schema".into());
        }
        if !matches!(self.project.as_str(), "prod" | "test")
            || !safe_name(&self.instance)
            || !safe_name(&self.recovery_point)
            || !self.recovery_point.starts_with("backup-guests-")
            || !safe_name(&self.instance_id)
        {
            return Err("invalid journal identity".into());
        }
        if !matches!(self.instance_kind.as_str(), "container" | "virtual-machine")
            || !matches!(self.original_status.as_str(), "Running" | "Stopped")
        {
            return Err("invalid original instance state".into());
        }
        if self.snapshots.is_empty() || self.snapshots.len() > 2 {
            return Err("journal must include one or two volumes".into());
        }
        let mut volumes = BTreeSet::new();
        let mut primary = false;
        for item in &self.snapshots {
            if !matches!(item.pool.as_str(), "fast" | "bulk")
                || !safe_name(&item.volume)
                || item.snapshot != self.recovery_point
                || !volumes.insert((&item.pool, &item.volume))
            {
                return Err("invalid or duplicate snapshot intent".into());
            }
            if item.volume == format!("{}-persist", self.instance) && item.pool == "fast" {
                primary = true;
            } else if item.volume != format!("{}-persist-data", self.instance)
                && item.volume != format!("{}-data", self.instance)
            {
                return Err("snapshot is outside the service persistence allowlist".into());
            }
        }
        if !primary {
            return Err("required fast /persist snapshot missing".into());
        }
        Ok(())
    }

    pub(crate) fn committed(&self) -> Result<bool, String> {
        let path = Path::new("/var/lib/incus-backup/journals").join(self.directory_name());
        Ok(self.phase == Phase::Cleaned && read_journal(&path)? == *self)
    }

    fn directory_name(&self) -> String {
        format!("{}-{}-{}", self.project, self.instance, self.recovery_point)
    }

    fn same_intent(&self, other: &Self) -> bool {
        self.binding == other.binding
            && self.window == other.window
            && self.schema_version == other.schema_version
            && self.project == other.project
            && self.instance == other.instance
            && self.instance_kind == other.instance_kind
            && self.instance_id == other.instance_id
            && self.original_status == other.original_status
            && self.recovery_point == other.recovery_point
            && self.snapshots == other.snapshots
    }
}

// Borg jobs can start on different fleet threads. Only the single, locked
// production journal is shared. A weak reference cannot extend its lifetime.
static FLEET_LOCK: std::sync::Mutex<Vec<std::sync::Weak<File>>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn fleet_locks() -> Vec<std::sync::Arc<File>> {
    FLEET_LOCK
        .lock()
        .unwrap()
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Exclusive,
    Capture,
    Inspect,
}

fn acquire(lock: &File, shared: bool, wait: bool) -> Result<(), String> {
    let attempt = if shared {
        FileExt::try_lock_shared(lock)
    } else {
        lock.try_lock_exclusive()
    };
    if let Err(error) = attempt {
        if error.raw_os_error() != fs2::lock_contended_error().raw_os_error() {
            return Err(format!("cannot acquire backup operation lock: {error}"));
        }
        if !wait {
            return Err(format!("backup operation already locked: {error}"));
        }
        eprintln!("backup: waiting for the backup and lifecycle lock");
        let start = Instant::now();
        if shared {
            FileExt::lock_shared(lock)
        } else {
            lock.lock_exclusive()
        }
        .map_err(|e| format!("wait for backup operation lock: {e}"))?;
        eprintln!(
            "backup: acquired lock after {:.1}s",
            start.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

pub struct JournalStore {
    root: PathBuf,
    _lock: std::sync::Arc<File>,
    _writer: Option<std::sync::Arc<File>>,
    wait: bool,
    access: Access,
    acquired: std::time::Instant,
    permitted_lifecycle: Option<(String, bool)>,
}

impl Drop for JournalStore {
    fn drop(&mut self) {
        let held = self.acquired.elapsed();
        if held.as_secs() > 0 {
            eprintln!(
                "backup: backup and lifecycle lock held for {:.3}s",
                held.as_secs_f64()
            );
        }
    }
}

impl JournalStore {
    fn require_exclusive(&self) -> Result<(), String> {
        if self.access != Access::Exclusive {
            return Err("exclusive lifecycle lock required".into());
        }
        Ok(())
    }
    pub fn waits(&self) -> bool {
        self.wait
    }
    pub fn require_no_lifecycle(&self) -> Result<(), String> {
        let marker = self.root.join(".lifecycle");
        match fs::symlink_metadata(&marker) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
            Ok(metadata) if !metadata.file_type().is_file() => Err(format!(
                "invalid lifecycle marker at {}; inspect it manually before continuing",
                marker.display()
            )),
            Ok(_) => {
                let record: serde_json::Value =
                    serde_json::from_slice(&fs::read(&marker).map_err(|error| error.to_string())?)
                        .map_err(|error| {
                            format!("cannot read lifecycle marker {}: {error}", marker.display())
                        })?;
                let id = record["id"]
                    .as_str()
                    .filter(|value| safe_name(value))
                    .ok_or_else(|| format!("invalid lifecycle ID in {}", marker.display()))?;
                if self
                    .permitted_lifecycle
                    .as_ref()
                    .is_some_and(|(owner, _)| owner == id)
                {
                    Ok(())
                } else {
                    Err(self.lifecycle_guidance(id))
                }
            }
        }
    }

    pub fn lifecycle_guidance(&self, id: &str) -> String {
        let marker = self.root.join(".lifecycle");
        let record = fs::read(&marker)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        let target = record.as_ref().and_then(|record| {
            let command = record["command"].as_array()?;
            let words = command
                .iter()
                .map(serde_json::Value::as_str)
                .collect::<Option<Vec<_>>>()?;
            if !words.first()?.contains("deploy-guest") {
                return None;
            }
            // Interrupted operations from before the CLI rename remain resolvable.
            let action = words
                .iter()
                .position(|word| matches!(*word, "upgrade" | "rotate"))?;
            let project = *words.get(action + 1)?;
            let instance = *words.get(action + 2)?;
            if !matches!(project, "prod" | "test") || !safe_name(instance) {
                return None;
            }
            Some((project.to_owned(), instance.to_owned()))
        });
        let mut message = format!(
            "lifecycle {id} failed or was interrupted; backups and lifecycle operations are blocked.\n\
Inspect the marker and reconcile the service before clearing it:\n"
        );
        message.push_str(&format!("  sudo cat {}\n", marker.display()));
        if record
            .as_ref()
            .is_some_and(|r| r["command"][0] == "maintenance")
        {
            message.push_str("Confirm the workstation session ended. Check provider activity and compare signed inventory evidence before releasing the exclusion.\n");
        } else if let Some((project, instance)) = target {
            message.push_str(&format!(
                "  sudo incus info {instance} --project {project}\n"
            ));
            message.push_str(&format!(
                "  sudo incus config show {instance} --project {project}\n"
            ));
            message.push_str(&format!(
                "  sudo incus storage volume show fast {instance}-persist --project {project}\n"
            ));
            message.push_str(&format!(
                "  sudo incus storage volume snapshot list fast {instance}-persist --project {project}\n"
            ));
        } else {
            message.push_str("Inspect the affected instances, persistent volumes, snapshots and backup journals.\n");
            message.push_str("  sudo incus list --all-projects\n");
            message.push_str("  sudo backup-guests run --plan\n");
        }
        message.push_str("After inspection and any needed repair, clear this marker with:\n");
        message.push_str(&format!("  sudo backup-guests resolve-lifecycle {id}\n"));
        message.push_str(
            "This acknowledges reconciliation; it does not repair or roll back a service.",
        );
        message
    }

    pub fn is_final_backup(&self) -> bool {
        matches!(self.permitted_lifecycle, Some((_, true)))
    }

    /// In-memory permission for the lock supervisor's final stopped backup
    /// or its verified post-upgrade captures.
    /// Other processes still see the durable marker and remain blocked.
    pub fn permit_lifecycle(&mut self, id: &str) -> Result<(), String> {
        self.require_exclusive()?;
        let record: serde_json::Value = serde_json::from_slice(
            &fs::read(self.root.join(".lifecycle")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if record["id"].as_str() != Some(id) {
            return Err("lifecycle ID mismatch".into());
        }
        self.permitted_lifecycle = Some((id.into(), record["command"][0] != "scheduled-upgrades"));
        Ok(())
    }

    pub fn begin_lifecycle(&self, id: &str, command: &[String]) -> Result<(), String> {
        self.begin_lifecycle_with_details(id, command, serde_json::Value::Null)
    }

    pub fn begin_lifecycle_with_details(
        &self,
        id: &str,
        command: &[String],
        details: serde_json::Value,
    ) -> Result<(), String> {
        self.require_exclusive()?;
        self.require_no_lifecycle()?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.root.join(".lifecycle"))
            .map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(
            &mut file,
            &serde_json::json!({"id": id, "command": command, "details": details}),
        )
        .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        sync_directory(&self.root)
    }

    pub fn resolve_lifecycle(&self, id: &str) -> Result<(), String> {
        self.require_exclusive()?;
        let path = self.root.join(".lifecycle");
        if !fs::symlink_metadata(&path)
            .map_err(|e| e.to_string())?
            .is_file()
        {
            return Err("invalid lifecycle journal".into());
        }
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        if record["id"].as_str() != Some(id) {
            return Err("lifecycle ID mismatch".into());
        }
        fs::remove_file(path).map_err(|e| e.to_string())?;
        sync_directory(&self.root)
    }

    /// Keep the lock in the lifecycle child if its supervising process dies.
    pub fn inherit_lock(&self) -> Result<(), String> {
        self.require_exclusive()?;
        use std::os::fd::AsRawFd;
        let fd = self._lock.as_raw_fd();
        // SAFETY: fd is owned by this store and remains open for both calls.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
            return Err(format!(
                "inherit lifecycle lock: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
    pub fn open(root: &Path) -> Result<Self, String> {
        Self::open_with_wait(root, false)
    }

    pub fn open_with_wait(root: &Path, wait: bool) -> Result<Self, String> {
        Self::open_mode(root, wait, Access::Exclusive, false)
    }

    // Only per-repository backups and remote reads may share the lifecycle
    // barrier. The directory flock still admits exactly one capture runner.
    pub fn capture(root: &Path, wait: bool) -> Result<Self, String> {
        Self::open_mode(root, wait, Access::Capture, false)
    }

    pub fn inspection(root: &Path, wait: bool) -> Result<Self, String> {
        Self::open_mode(root, wait, Access::Inspect, false)
    }

    pub fn host_recovery(root: &Path, wait: bool) -> Result<Self, String> {
        Self::open_mode(root, wait, Access::Exclusive, true)
    }

    fn open_mode(root: &Path, wait: bool, access: Access, recovery: bool) -> Result<Self, String> {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(root)
            .map_err(|e| format!("create journal directory: {e}"))?;
        let metadata =
            fs::symlink_metadata(root).map_err(|e| format!("inspect journal directory: {e}"))?;
        if !metadata.file_type().is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err("journal directory must be a private directory".into());
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(root.join(".lock"))
            .map_err(|e| format!("open journal lock: {e}"))?;
        let writer = if access == Access::Capture {
            let file = File::open(root).map_err(|e| e.to_string())?;
            acquire(&file, false, wait)?;
            Some(std::sync::Arc::new(file))
        } else {
            None
        };
        acquire(&lock, access != Access::Exclusive, wait)?;
        if !recovery
            && access != Access::Inspect
            && root
                .parent()
                .is_some_and(|p| p.join("host/automatic.json").try_exists().unwrap_or(true))
        {
            return Err(
                "automatic host change pending. Inspect deploy host pending before making changes"
                    .into(),
            );
        }
        let lock = std::sync::Arc::new(lock);
        if root == Path::new("/var/lib/incus-backup/journals") {
            *FLEET_LOCK.lock().unwrap() = std::iter::once(&lock)
                .chain(writer.iter())
                .map(std::sync::Arc::downgrade)
                .collect();
        }
        Ok(Self {
            root: root.to_path_buf(),
            _lock: lock,
            _writer: writer,
            wait,
            access,
            acquired: std::time::Instant::now(),
            permitted_lifecycle: None,
        })
    }

    fn directory(&self, journal: &Journal) -> PathBuf {
        self.root.join(journal.directory_name())
    }

    pub fn create(&self, journal: &Journal) -> Result<(), String> {
        if self.access == Access::Inspect {
            return Err("read-only journal lock".into());
        }
        journal.validate()?;
        if journal.phase != Phase::Prepared {
            return Err("new journal must begin prepared".into());
        }
        let directory = self.directory(journal);
        DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|e| format!("create recovery point: {e}"))?;
        sync_directory(&self.root)?;
        write_atomic(&directory, journal)
    }

    pub fn advance(&self, next: &Journal) -> Result<(), String> {
        if self.access == Access::Inspect {
            return Err("read-only journal lock".into());
        }
        next.validate()?;
        let directory = self.directory(next);
        let current = read_journal(&directory)?;
        if !current.same_intent(next) || !current.phase.can_advance_to(next.phase) {
            return Err("journal intent or phase changed unexpectedly".into());
        }
        write_atomic(&directory, next)
    }

    pub fn pending(&self) -> Result<Vec<Journal>, String> {
        Self::inspect(&self.root)
    }

    /// Advisory read of atomically published records. Never authorizes a mutation.
    pub fn inspect(root: &Path) -> Result<Vec<Journal>, String> {
        let mut journals = Vec::new();
        for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_name() == ".lock" || entry.file_name() == ".lifecycle" {
                continue;
            }
            if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                return Err(format!(
                    "unexpected journal entry: {}",
                    entry.path().display()
                ));
            }
            let journal = read_journal(&entry.path())?;
            if entry.file_name().as_os_str() != std::ffi::OsStr::new(&journal.directory_name()) {
                return Err("journal path and identity disagree".into());
            }
            journals.push(journal);
        }
        journals.sort_by_cached_key(Journal::directory_name);
        Ok(journals)
    }
}

fn read_journal(directory: &Path) -> Result<Journal, String> {
    let mut data = Vec::new();
    File::open(directory.join("state.json"))
        .map_err(|e| format!("open journal: {e}"))?
        .take(1024 * 1024)
        .read_to_end(&mut data)
        .map_err(|e| format!("read journal: {e}"))?;
    let journal: Journal =
        serde_json::from_slice(&data).map_err(|e| format!("parse journal: {e}"))?;
    journal.validate()?;
    Ok(journal)
}

fn sync_directory(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|e| format!("sync journal directory: {e}"))
}

fn write_atomic(directory: &Path, journal: &Journal) -> Result<(), String> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let temporary = directory.join(format!(".state-{}-{nonce}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|e| format!("create temporary journal: {e}"))?;
    let data = serde_json::to_vec_pretty(journal).map_err(|e| e.to_string())?;
    if let Err(error) = file.write_all(&data).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("sync temporary journal: {error}"));
    }
    fs::rename(&temporary, directory.join("state.json"))
        .map_err(|e| format!("replace journal: {e}"))?;
    sync_directory(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    fn fixture() -> Journal {
        Journal {
            binding: None,
            window: None,
            schema_version: 1,
            project: "test".into(),
            instance: "app".into(),
            instance_kind: "virtual-machine".into(),
            instance_id: "fixture-uuid".into(),
            original_status: "Running".into(),
            recovery_point: "backup-guests-1".into(),
            snapshots: vec![
                SnapshotIntent {
                    pool: "fast".into(),
                    volume: "app-persist".into(),
                    snapshot: "backup-guests-1".into(),
                },
                SnapshotIntent {
                    pool: "bulk".into(),
                    volume: "app-persist-data".into(),
                    snapshot: "backup-guests-1".into(),
                },
            ],
            phase: Phase::Prepared,
        }
    }

    fn temporary_root() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "backup-guests-journal-{}-{nonce}-{}",
            std::process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ))
    }

    // A subprocess spawned by another parallel test can briefly hold a copy
    // of our lock descriptor between fork and exec. Reopen tests check durable
    // state after release. Keep the concurrent-writer assertion nonblocking.
    fn reopen(root: &Path) -> JournalStore {
        JournalStore::open_with_wait(root, true).unwrap()
    }

    #[test]
    fn own_final_backup_permission_does_not_survive_reopen_or_allow_another_lifecycle() {
        let path = temporary_root();
        {
            let mut store = JournalStore::open(&path).unwrap();
            store
                .begin_lifecycle("removal-test", &["remove".into()])
                .unwrap();
            assert!(store.require_no_lifecycle().is_err());
            assert!(store.permit_lifecycle("wrong").is_err());
            assert!(!store.is_final_backup());
            store.permit_lifecycle("removal-test").unwrap();
            assert!(store.is_final_backup());
            store.require_no_lifecycle().unwrap();
        }
        let store = reopen(&path);
        assert!(store.require_no_lifecycle().is_err());
        store.resolve_lifecycle("removal-test").unwrap();
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn lifecycle_marker_survives_reopen_and_requires_exact_resolution() {
        let root = temporary_root();
        {
            let store = JournalStore::open(&root).unwrap();
            store
                .begin_lifecycle("lifecycle-test", &["upgrade".into()])
                .unwrap();
            assert!(store.require_no_lifecycle().is_err());
            assert!(store.pending().unwrap().is_empty());
        }
        let store = reopen(&root);
        assert!(store.require_no_lifecycle().is_err());
        assert!(store.resolve_lifecycle("wrong").is_err());
        store.resolve_lifecycle("lifecycle-test").unwrap();
        store.require_no_lifecycle().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inspections_allow_one_capture_and_exclude_lifecycle_changes() {
        let root = temporary_root();
        let reader = JournalStore::inspection(&root, false).unwrap();
        let writer = JournalStore::capture(&root, false).unwrap();
        assert!(JournalStore::inspection(&root, false).is_ok());
        assert!(reader.create(&fixture()).is_err());
        assert!(writer.begin_lifecycle("test", &[]).is_err());
        assert!(reader.begin_lifecycle("test", &[]).is_err());
        assert!(JournalStore::open(&root).is_err());
        assert!(JournalStore::capture(&root, false).is_err());
        drop(writer);
        assert!(JournalStore::open(&root).is_err());
        drop(reader);
        let exclusive = reopen(&root);
        assert!(JournalStore::inspection(&root, false).is_err());
        assert!(JournalStore::capture(&root, false).is_err());
        drop(exclusive);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persists_intent_across_reopen_and_rejects_concurrent_writer() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let journal = fixture();
        store.create(&journal).unwrap();
        assert!(JournalStore::open(&root).is_err());
        assert_eq!(JournalStore::inspect(&root).unwrap(), vec![journal.clone()]);
        assert!(store.create(&journal).is_err());
        let mut next = journal.clone();
        next.phase = Phase::Quiescing;
        store.advance(&next).unwrap();
        drop(store);
        let reopened = reopen(&root);
        assert_eq!(reopened.pending().unwrap(), vec![next]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn waiting_for_lock_preserves_failed_lifecycle_marker() {
        use std::sync::mpsc;
        use std::time::Duration;

        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        store
            .begin_lifecycle("failed-rotation", &["rotate".into()])
            .unwrap();
        let (started, ready) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let waiting_root = root.clone();
        // Model the inherited descriptor without racing a real subprocess.
        let inherited = store._lock.try_clone().unwrap();
        drop(store);
        assert!(JournalStore::open(&root).is_err());
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            let store = reopen(&waiting_root);
            finished.send(store.require_no_lifecycle()).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            result.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(inherited);
        assert!(result
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap_err()
            .contains("failed-rotation"));
        worker.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_phase_skips_and_changed_volume_set() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let journal = fixture();
        store.create(&journal).unwrap();
        let mut next = journal.clone();
        next.phase = Phase::Snapshotted;
        assert!(store.advance(&next).is_err());
        next.phase = Phase::Quiescing;
        next.snapshots.pop();
        assert!(store.advance(&next).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_corrupt_and_incomplete_recovery_state() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let journal = fixture();
        store.create(&journal).unwrap();
        let directory = store.directory(&journal);
        fs::write(directory.join(".state-interrupted.tmp"), b"partial").unwrap();
        assert_eq!(store.pending().unwrap(), vec![journal]);
        let orphan = root.join("test-orphan-backup-guests-2");
        fs::create_dir(&orphan).unwrap();
        assert!(store.pending().is_err());
        fs::remove_dir(orphan).unwrap();
        fs::write(directory.join("state.json"), b"corrupt").unwrap();
        assert!(store.pending().is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_unsafe_or_ambiguous_snapshot_intent() {
        let mut journal = fixture();
        journal.project = "prod/../test".into();
        assert!(journal.validate().is_err());
        journal = fixture();
        journal.snapshots[1].snapshot = "other".into();
        assert!(journal.validate().is_err());
        journal = fixture();
        journal.snapshots[1] = journal.snapshots[0].clone();
        assert!(journal.validate().is_err());
    }

    #[test]
    fn accepts_both_service_volumes_on_fast() {
        let mut journal = fixture();
        journal.snapshots[1].pool = "fast".into();
        journal.validate().unwrap();
    }

    #[test]
    fn refuses_world_readable_journal_directory() {
        let root = temporary_root();
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(JournalStore::open(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
