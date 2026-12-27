//! Scratch is independent of the backup role list. Never adopt populated storage.
use service_support::persistence::{
    check_mount, check_volume, empty_directory_tree, mount_for, Persistence,
};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state = Persistence::load(Path::new("/etc/guest-state.json"))?;
    check_mount(&state)?;
    let path = Path::new("/scratch");
    let mount = mount_for(path, true)?;
    if fs::canonicalize(path)? != path
        || state.instance_type != "container"
        || state.roles().iter().any(|role| {
            mount_for(Path::new(&format!("/{role}")), true).is_ok_and(|m| m.device == mount.device)
        })
    {
        return Err("expected a distinct scratch filesystem".into());
    }
    match std::env::args().nth(1).as_deref() {
        Some("initialize") => {
            if !empty_directory_tree(path)? {
                return Err("scratch initialization requires an empty volume".into());
            }
            let mut marker = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path.join(".incus-service-volume"))?;
            writeln!(
                marker,
                "{}:{}:scratch:{}-scratch",
                state.project, state.service, state.service
            )?;
            marker.sync_all()?;
            File::open(path)?.sync_all()?;
        }
        Some("status") => (),
        _ => return Err("expected initialize or status".into()),
    }
    Ok(check_volume(&state, "scratch")?)
}
