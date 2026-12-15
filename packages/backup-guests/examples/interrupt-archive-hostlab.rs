//! Exit after durable archive commit, deliberately bypassing Stage's destructor.
use backup_guests::archive::BorgClient;
use backup_guests::journal::{JournalStore, Phase};
use backup_guests::staging::Stage;
use std::path::Path;
use std::process::Command;

fn main() -> Result<(), String> {
    if !Path::new("/etc/incus-backup-synthetic-host-lab").is_file() {
        return Err("requires a marked synthetic host".into());
    }
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    store.require_no_lifecycle()?;
    let pending: Vec<_> = store
        .pending()?
        .into_iter()
        .filter(|point| !matches!(point.phase, Phase::Cleaned | Phase::Abandoned))
        .collect();
    if pending.len() != 1
        || pending[0].instance != "hostlab-app"
        || pending[0].phase != Phase::Resumed
    {
        return Err("expected one resumed hostlab-app recovery point".into());
    }
    let hostname = Command::new("hostname")
        .arg("-s")
        .output()
        .map_err(|e| e.to_string())?;
    if !hostname.status.success() {
        return Err("cannot read hostname".into());
    }
    let hostname = String::from_utf8(hostname.stdout).map_err(|e| e.to_string())?;
    let stage = Stage::prepare(
        &pending[0],
        hostname.trim(),
        Path::new("/run/incus-backup/hostlab-app"),
    )?;
    let borg = BorgClient::new(&std::env::var("BORG_REPO").map_err(|e| e.to_string())?)?;
    borg.archive_and_record(&store, &pending[0], hostname.trim(), stage.path())?;
    std::process::exit(99);
}
