use incus_backup::incus_backend::IncusCli;
use incus_backup::journal::{Journal, JournalStore, Phase, SnapshotIntent};
use incus_backup::snapshot::{capture, SnapshotBackend};
use std::path::Path;

fn main() -> Result<(), String> {
    if !Path::new("/etc/incus-backup-synthetic-host-lab").is_file() {
        return Err("this example is restricted to a marked synthetic host lab".into());
    }
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 4 || !args[1].starts_with("hostlab-") {
        return Err("usage: capture-hostlab hostlab-INSTANCE JOURNAL_ROOT RECOVERY_POINT".into());
    }
    let backend = IncusCli::production_local();
    let state = backend.instance("prod", &args[1])?;
    let intent = Journal {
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
