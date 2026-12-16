use backup_guests::archive::BorgClient;
use backup_guests::journal::JournalStore;
use backup_guests::staging::Stage;
use std::path::Path;

fn main() -> Result<(), String> {
    if !Path::new("/etc/incus-backup-synthetic-host-lab").is_file() {
        return Err("this example is restricted to a marked synthetic host lab".into());
    }
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 5 || !args[4].starts_with("hostlab-") {
        return Err(
            "usage: archive-managed-hostlab JOURNAL_ROOT STAGE REPOSITORY hostlab-INSTANCE".into(),
        );
    }
    let store = JournalStore::open(Path::new(&args[1]))?;
    let pending = store.pending()?;
    if pending.len() != 1 || pending[0].instance != args[4] {
        return Err("expected exactly one synthetic host-lab recovery point".into());
    }
    let stage = Stage::prepare(&pending[0], "hostlab", Path::new(&args[2]))?;
    let borg = BorgClient::new(&args[3])?;
    let (archive, _) = borg.archive_and_record(&store, &pending[0], "hostlab", stage.path())?;
    stage.close()?;
    println!("{archive}");
    Ok(())
}
