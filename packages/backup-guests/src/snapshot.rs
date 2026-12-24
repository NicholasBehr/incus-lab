use crate::journal::{Journal, JournalStore, Phase, SnapshotIntent};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceState {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub ephemeral: bool,
}

/// Implementations must scope every lookup and action to `project`, and
/// `volume_attached` must prove the named custom filesystem volume has exactly
/// this instance as its owner and is mounted at the contract path.
pub trait SnapshotBackend {
    fn instance(&self, project: &str, name: &str) -> Result<InstanceState, String>;
    fn volume_attached(
        &self,
        project: &str,
        name: &str,
        volume: &SnapshotIntent,
    ) -> Result<bool, String>;
    fn snapshot_exists(&self, project: &str, volume: &SnapshotIntent) -> Result<bool, String>;
    fn stop_gracefully(&self, project: &str, name: &str) -> Result<(), String>;
    fn create_snapshot(&self, project: &str, volume: &SnapshotIntent) -> Result<(), String>;
    fn start(&self, project: &str, name: &str) -> Result<(), String>;
}

fn expect_instance<B: SnapshotBackend>(
    backend: &B,
    journal: &Journal,
    expected_status: &str,
) -> Result<(), String> {
    let current = backend.instance(&journal.project, &journal.instance)?;
    if current.id != journal.instance_id
        || current.kind != journal.instance_kind
        || current.status != expected_status
        || current.ephemeral
    {
        return Err(format!(
            "instance identity or state changed; expected {} {}",
            journal.instance_id, expected_status
        ));
    }
    Ok(())
}

/// Capture one quiesced snapshot set. This does not create a Borg archive or
/// remove snapshots. On any error the journal remains for reconciliation; a
/// partial set is never labeled snapshotted or resumed.
pub fn capture<B: SnapshotBackend>(
    store: &JournalStore,
    backend: &B,
    intent: &Journal,
) -> Result<Journal, String> {
    let (mut batch, _) = CaptureBatch::open(store)?;
    batch.capture(backend, intent)
}

/// One inventory under the caller's lifecycle lock. Only the producer creates
/// journals, and each service can enter a batch at most once. The uploader
/// advances existing journals independently with atomic, durable transitions.
pub struct CaptureBatch<'a> {
    store: &'a JournalStore,
    occupied: std::collections::BTreeSet<(String, String)>,
}

impl<'a> CaptureBatch<'a> {
    pub fn open(store: &'a JournalStore) -> Result<(Self, Vec<Journal>), String> {
        store.require_no_lifecycle()?;
        let pending: Vec<_> = store
            .pending()?
            .into_iter()
            .filter(|j| !matches!(j.phase, Phase::Cleaned | Phase::Abandoned))
            .collect();
        let occupied = pending
            .iter()
            .map(|j| (j.project.clone(), j.instance.clone()))
            .collect();
        Ok((Self { store, occupied }, pending))
    }

    pub fn capture<B: SnapshotBackend>(
        &mut self,
        backend: &B,
        intent: &Journal,
    ) -> Result<Journal, String> {
        let store = self.store;
        store.require_no_lifecycle()?;
        intent.validate()?;
        if intent.phase != Phase::Prepared {
            return Err("capture requires a prepared intent".into());
        }
        if !self
            .occupied
            .insert((intent.project.clone(), intent.instance.clone()))
        {
            return Err("pending recovery point requires reconciliation".into());
        }
        expect_instance(backend, intent, &intent.original_status)?;
        for volume in &intent.snapshots {
            if !backend.volume_attached(&intent.project, &intent.instance, volume)? {
                return Err(format!(
                    "{} is no longer attached exclusively",
                    volume.volume
                ));
            }
            if backend.snapshot_exists(&intent.project, volume)? {
                return Err(format!("snapshot already exists: {}", volume.snapshot));
            }
        }

        store.create(intent)?;
        let mut journal = intent.clone();
        journal.phase = Phase::Quiescing;
        store.advance(&journal)?;

        if intent.original_status == "Running" {
            let started = std::time::Instant::now();
            crate::progress::emit(
                &intent.instance,
                crate::progress::Event::Phase("Stopping".into()),
            );
            crate::progress::emit(&intent.instance, crate::progress::Event::DowntimeStart);
            backend.stop_gracefully(&intent.project, &intent.instance)?;
            timing(&intent.instance, "shutdown", started);
        }
        let started = std::time::Instant::now();
        crate::progress::emit(
            &intent.instance,
            crate::progress::Event::Phase("Snapshots".into()),
        );
        expect_instance(backend, intent, "Stopped")?;

        for volume in &intent.snapshots {
            expect_instance(backend, intent, "Stopped")?;
            if !backend.volume_attached(&intent.project, &intent.instance, volume)? {
                return Err(format!(
                    "{} attachment changed during capture",
                    volume.volume
                ));
            }
            backend.create_snapshot(&intent.project, volume)?;
            if !backend.snapshot_exists(&intent.project, volume)? {
                return Err(format!(
                    "snapshot missing after creation: {}",
                    volume.snapshot
                ));
            }
        }
        expect_instance(backend, intent, "Stopped")?;
        journal.phase = Phase::Snapshotted;
        store.advance(&journal)?;

        timing(&intent.instance, "snapshot", started);
        resume_if_needed(store, backend, &journal)
    }
}

fn timing(name: &str, label: &str, start: std::time::Instant) {
    let ms = start.elapsed().as_millis() as u64;
    crate::progress::emit(name, crate::progress::Event::Timing(label.into(), ms));
    eprintln!("{name}  {label} {}", crate::progress::duration(ms));
}

/// Retry the restart after a complete snapshot set. A partial set remains in
/// `quiescing` and is never restarted automatically.
pub fn resume_if_needed<B: SnapshotBackend>(
    store: &JournalStore,
    backend: &B,
    journal: &Journal,
) -> Result<Journal, String> {
    journal.validate()?;
    if journal.phase != Phase::Snapshotted {
        return Err("restart requires a complete snapshot set".into());
    }
    if journal.original_status == "Stopped" {
        return Ok(journal.clone());
    }
    let state = backend.instance(&journal.project, &journal.instance)?;
    if state.id != journal.instance_id
        || state.kind != journal.instance_kind
        || state.ephemeral
        || !matches!(state.status.as_str(), "Stopped" | "Running")
    {
        return Err("instance changed before restart reconciliation".into());
    }
    for volume in &journal.snapshots {
        if !backend.volume_attached(&journal.project, &journal.instance, volume)?
            || !backend.snapshot_exists(&journal.project, volume)?
        {
            return Err(format!("snapshot or attachment changed: {}", volume.volume));
        }
    }
    if state.status == "Stopped" {
        let started = std::time::Instant::now();
        crate::progress::emit(
            &journal.instance,
            crate::progress::Event::Phase("Restarting".into()),
        );
        backend.start(&journal.project, &journal.instance)?;
        expect_instance(backend, journal, "Running")?;
        timing(&journal.instance, "restart", started);
    }
    crate::progress::emit(&journal.instance, crate::progress::Event::DowntimeEnd);
    let mut resumed = journal.clone();
    resumed.phase = Phase::Resumed;
    store.advance(&resumed)?;
    Ok(resumed)
}

/// Explicit operator recovery: preserve incomplete snapshots, never archive them.
/// The durable abandoning phase makes a failed restart retryable.
pub fn abandon_capture<B: SnapshotBackend>(
    store: &JournalStore,
    backend: &B,
    journal: &Journal,
) -> Result<Journal, String> {
    journal.validate()?;
    if !matches!(
        journal.phase,
        Phase::Prepared | Phase::Quiescing | Phase::Abandoning
    ) {
        return Err("only an incomplete capture may be abandoned".into());
    }
    let state = backend.instance(&journal.project, &journal.instance)?;
    if state.id != journal.instance_id
        || state.kind != journal.instance_kind
        || state.ephemeral
        || !matches!(state.status.as_str(), "Running" | "Stopped")
    {
        return Err("instance changed before capture abandonment".into());
    }
    for volume in &journal.snapshots {
        if !backend.volume_attached(&journal.project, &journal.instance, volume)? {
            return Err("volume changed before capture abandonment".into());
        }
    }
    let mut abandoned = journal.clone();
    if abandoned.phase != Phase::Abandoning {
        abandoned.phase = Phase::Abandoning;
        store.advance(&abandoned)?;
    }
    if journal.original_status == "Running" && state.status == "Stopped" {
        backend.start(&journal.project, &journal.instance)?;
        expect_instance(backend, journal, "Running")?;
    }
    if journal.original_status == "Running" {
        crate::progress::emit(&journal.instance, crate::progress::Event::DowntimeEnd);
    }
    abandoned.phase = Phase::Abandoned;
    store.advance(&abandoned)?;
    Ok(abandoned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Mock {
        state: RefCell<InstanceState>,
        snapshots: RefCell<BTreeSet<String>>,
        events: RefCell<Vec<String>>,
        fail_snapshot: Option<String>,
        attached: bool,
        stop_keeps_running: bool,
        fail_start: bool,
    }

    impl Mock {
        fn new(status: &str) -> Self {
            Self {
                state: RefCell::new(InstanceState {
                    id: "fixture-uuid".into(),
                    kind: "virtual-machine".into(),
                    status: status.into(),
                    ephemeral: false,
                }),
                snapshots: RefCell::new(BTreeSet::new()),
                events: RefCell::new(Vec::new()),
                fail_snapshot: None,
                attached: true,
                stop_keeps_running: false,
                fail_start: false,
            }
        }
    }

    impl SnapshotBackend for Mock {
        fn instance(&self, _project: &str, _name: &str) -> Result<InstanceState, String> {
            Ok(self.state.borrow().clone())
        }
        fn volume_attached(
            &self,
            _project: &str,
            _name: &str,
            _volume: &SnapshotIntent,
        ) -> Result<bool, String> {
            Ok(self.attached)
        }
        fn snapshot_exists(&self, _project: &str, volume: &SnapshotIntent) -> Result<bool, String> {
            Ok(self.snapshots.borrow().contains(&volume.volume))
        }
        fn stop_gracefully(&self, _project: &str, _name: &str) -> Result<(), String> {
            self.events.borrow_mut().push("stop".into());
            if !self.stop_keeps_running {
                self.state.borrow_mut().status = "Stopped".into();
            }
            Ok(())
        }
        fn create_snapshot(&self, _project: &str, volume: &SnapshotIntent) -> Result<(), String> {
            self.events
                .borrow_mut()
                .push(format!("snapshot:{}", volume.volume));
            if self.fail_snapshot.as_deref() == Some(&volume.volume) {
                return Err("injected snapshot failure".into());
            }
            self.snapshots.borrow_mut().insert(volume.volume.clone());
            Ok(())
        }
        fn start(&self, _project: &str, _name: &str) -> Result<(), String> {
            self.events.borrow_mut().push("start".into());
            if self.fail_start {
                return Err("injected start failure".into());
            }
            self.state.borrow_mut().status = "Running".into();
            Ok(())
        }
    }

    fn intent(status: &str) -> Journal {
        Journal {
            binding: None,
            window: None,
            schema_version: 1,
            project: "test".into(),
            instance: "app".into(),
            instance_kind: "virtual-machine".into(),
            instance_id: "fixture-uuid".into(),
            original_status: status.into(),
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
            "backup-guests-capture-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn unrelated_pending_capture_does_not_block_an_exclusive_service() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let mut pending = intent("Running");
        pending.instance = "other".into();
        for volume in &mut pending.snapshots {
            volume.volume = volume.volume.replace("app-", "other-");
        }
        store.create(&pending).unwrap();
        let backend = Mock::new("Running");
        assert_eq!(
            capture(&store, &backend, &intent("Running")).unwrap().phase,
            Phase::Resumed
        );
        assert!(capture(&store, &backend, &intent("Running")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn captures_both_volumes_before_resuming_running_service() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let backend = Mock::new("Running");
        let result = capture(&store, &backend, &intent("Running")).unwrap();
        assert_eq!(result.phase, Phase::Resumed);
        assert_eq!(store.pending().unwrap(), vec![result]);
        assert_eq!(
            backend.events.into_inner(),
            vec![
                "stop",
                "snapshot:app-persist",
                "snapshot:app-persist-data",
                "start"
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn captures_two_distinct_volumes_in_one_pool() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let backend = Mock::new("Running");
        let mut same_pool = intent("Running");
        same_pool.snapshots[1].pool = "fast".into();
        let result = capture(&store, &backend, &same_pool).unwrap();
        assert_eq!(result.phase, Phase::Resumed);
        assert_eq!(result.snapshots[0].pool, "fast");
        assert_eq!(result.snapshots[1].pool, "fast");
        assert_ne!(result.snapshots[0].volume, result.snapshots[1].volume);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preserves_stopped_service_state() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let backend = Mock::new("Stopped");
        let result = capture(&store, &backend, &intent("Stopped")).unwrap();
        assert_eq!(result.phase, Phase::Snapshotted);
        assert_eq!(backend.state.borrow().status, "Stopped");
        assert!(!backend
            .events
            .borrow()
            .iter()
            .any(|event| event == "start" || event == "stop"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incomplete_set_never_resumes_or_advances() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let mut backend = Mock::new("Running");
        backend.fail_snapshot = Some("app-persist-data".into());
        assert!(capture(&store, &backend, &intent("Running")).is_err());
        assert_eq!(store.pending().unwrap()[0].phase, Phase::Quiescing);
        assert_eq!(backend.state.borrow().status, "Stopped");
        assert!(!backend.events.borrow().iter().any(|event| event == "start"));
        let pending = store.pending().unwrap().remove(0);
        let preserved = backend.snapshots.borrow().clone();
        backend.state.borrow_mut().id = "replacement".into();
        assert!(abandon_capture(&store, &backend, &pending).is_err());
        assert_eq!(backend.state.borrow().status, "Stopped");
        backend.state.borrow_mut().id = pending.instance_id.clone();
        backend.fail_start = true;
        assert!(abandon_capture(&store, &backend, &pending).is_err());
        let retry = store.pending().unwrap().remove(0);
        assert_eq!(retry.phase, Phase::Abandoning);
        backend.fail_start = false;
        let abandoned = abandon_capture(&store, &backend, &retry).unwrap();
        assert_eq!(abandoned.phase, Phase::Abandoned);
        assert_eq!(backend.state.borrow().status, "Running");
        assert_eq!(*backend.snapshots.borrow(), preserved);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_ephemeral_or_preexisting_snapshot_before_journal() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let backend = Mock::new("Running");
        backend.state.borrow_mut().ephemeral = true;
        assert!(capture(&store, &backend, &intent("Running")).is_err());
        assert!(store.pending().unwrap().is_empty());
        backend.state.borrow_mut().ephemeral = false;
        backend.snapshots.borrow_mut().insert("app-persist".into());
        assert!(capture(&store, &backend, &intent("Running")).is_err());
        assert!(store.pending().unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn batch_never_captures_the_same_service_twice() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let backend = Mock::new("Running");
        let (mut batch, pending) = CaptureBatch::open(&store).unwrap();
        assert!(pending.is_empty());
        let original = intent("Running");
        batch.capture(&backend, &original).unwrap();
        let events = backend.events.borrow().clone();
        assert!(batch.capture(&backend, &original).is_err());
        assert_eq!(events, *backend.events.borrow());
        let (mut reopened, pending) = CaptureBatch::open(&store).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(reopened.capture(&backend, &original).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_snapshots_when_graceful_stop_does_not_quiesce() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let mut backend = Mock::new("Running");
        backend.stop_keeps_running = true;
        assert!(capture(&store, &backend, &intent("Running")).is_err());
        assert_eq!(store.pending().unwrap()[0].phase, Phase::Quiescing);
        assert_eq!(backend.events.borrow().as_slice(), ["stop"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_restart_keeps_complete_snapshot_set() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let mut backend = Mock::new("Running");
        backend.fail_start = true;
        assert!(capture(&store, &backend, &intent("Running")).is_err());
        assert_eq!(store.pending().unwrap()[0].phase, Phase::Snapshotted);
        assert_eq!(backend.snapshots.borrow().len(), 2);
        assert_eq!(backend.state.borrow().status, "Stopped");
        backend.fail_start = false;
        let pending = store.pending().unwrap().remove(0);
        let resumed = resume_if_needed(&store, &backend, &pending).unwrap();
        assert_eq!(resumed.phase, Phase::Resumed);
        assert_eq!(backend.state.borrow().status, "Running");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restart_replay_records_already_running_service_without_starting_twice() {
        let root = temporary_root();
        let store = JournalStore::open(&root).unwrap();
        let backend = Mock::new("Running");
        let journal = intent("Running");
        store.create(&journal).unwrap();
        let mut pending = journal.clone();
        pending.phase = Phase::Quiescing;
        store.advance(&pending).unwrap();
        pending.phase = Phase::Snapshotted;
        store.advance(&pending).unwrap();
        for volume in &pending.snapshots {
            backend.snapshots.borrow_mut().insert(volume.volume.clone());
        }
        let resumed = resume_if_needed(&store, &backend, &pending).unwrap();
        assert_eq!(resumed.phase, Phase::Resumed);
        assert!(backend.events.borrow().is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
