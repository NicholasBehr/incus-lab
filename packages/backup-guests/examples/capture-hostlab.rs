use backup_guests::incus_backend::IncusCli;
use backup_guests::journal::{Journal, JournalStore, Phase, SnapshotIntent};
use backup_guests::snapshot::{capture, InstanceState, SnapshotBackend};
use std::cell::Cell;
use std::path::Path;

struct FaultBackend {
    inner: IncusCli,
    snapshots: Cell<usize>,
    fault: String,
}

impl SnapshotBackend for FaultBackend {
    fn instance(&self, project: &str, name: &str) -> Result<InstanceState, String> {
        self.inner.instance(project, name)
    }
    fn volume_attached(
        &self,
        project: &str,
        name: &str,
        volume: &SnapshotIntent,
    ) -> Result<bool, String> {
        self.inner.volume_attached(project, name, volume)
    }
    fn snapshot_exists(&self, project: &str, volume: &SnapshotIntent) -> Result<bool, String> {
        self.inner.snapshot_exists(project, volume)
    }
    fn stop_gracefully(&self, project: &str, name: &str) -> Result<(), String> {
        if self.fault == "before-stop" {
            std::process::exit(99);
        }
        self.inner.stop_gracefully(project, name)?;
        if self.fault == "after-stop" {
            std::process::exit(99);
        }
        Ok(())
    }
    fn create_snapshot(&self, project: &str, volume: &SnapshotIntent) -> Result<(), String> {
        self.inner.create_snapshot(project, volume)?;
        self.snapshots.set(self.snapshots.get() + 1);
        if self.fault == format!("after-snapshot-{}", self.snapshots.get()) {
            std::process::exit(99);
        }
        Ok(())
    }
    fn start(&self, project: &str, name: &str) -> Result<(), String> {
        if self.fault == "before-start" {
            std::process::exit(99);
        }
        self.inner.start(project, name)?;
        if self.fault == "after-start" {
            std::process::exit(99);
        }
        Ok(())
    }
}

fn main() -> Result<(), String> {
    if !Path::new("/etc/incus-backup-synthetic-host-lab").is_file() {
        return Err("this example is restricted to a marked synthetic host lab".into());
    }
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 || !args[1].starts_with("hostlab-") {
        return Err("usage: capture-hostlab hostlab-INSTANCE JOURNAL_ROOT RECOVERY_POINT".into());
    }
    let backend = FaultBackend {
        inner: IncusCli::production_local(),
        snapshots: Cell::new(0),
        fault: std::env::var("HOSTLAB_CAPTURE_FAULT").unwrap_or_default(),
    };
    let state = backend.instance("prod", &args[1])?;
    let intent = Journal {
        binding: None,
        window: None,
        schema_version: 1,
        project: "prod".into(),
        instance: args[1].clone(),
        instance_kind: state.kind,
        instance_id: state.id,
        original_status: state.status,
        recovery_point: args[3].clone(),
        snapshots: vec![
            SnapshotIntent {
                pool: "fast".into(),
                volume: format!("{}-persist", args[1]),
                snapshot: args[3].clone(),
            },
            SnapshotIntent {
                pool: "bulk".into(),
                volume: format!("{}-persist-data", args[1]),
                snapshot: args[3].clone(),
            },
        ],
        phase: Phase::Prepared,
    };
    let store = JournalStore::open(Path::new(&args[2]))?;
    let result = capture(&store, &backend, &intent)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
    );
    Ok(())
}
