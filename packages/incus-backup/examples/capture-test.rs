use incus_backup::incus_backend::IncusCli;
use incus_backup::journal::{Journal, JournalStore, Phase, SnapshotIntent};
use incus_backup::snapshot::{capture, SnapshotBackend};
use std::path::Path;

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 6 {
        return Err(
            "usage: capture-test REMOTE INSTANCE SECONDARY_POOL_OR_NONE JOURNAL_ROOT RECOVERY_POINT"
                .into(),
        );
    }
    let backend = IncusCli::test_remote(&args[1])?;
    let state = backend.instance("test", &args[2])?;
    let mut snapshots = vec![SnapshotIntent {
        pool: "fast".into(),
        volume: format!("{}-persist", args[2]),
        snapshot: args[5].clone(),
    }];
    if args[3] != "none" {
        snapshots.push(SnapshotIntent {
            pool: args[3].clone(),
            volume: format!("{}-persist-data", args[2]),
            snapshot: args[5].clone(),
        });
    }
    let intent = Journal {
        schema_version: 1,
        project: "test".into(),
        instance: args[2].clone(),
        instance_kind: state.kind,
        instance_id: state.id,
        original_status: state.status,
        recovery_point: args[5].clone(),
        snapshots,
        phase: Phase::Prepared,
    };
    let store = JournalStore::open(Path::new(&args[4]))?;
    let result = capture(&store, &backend, &intent)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
    );
    Ok(())
}
