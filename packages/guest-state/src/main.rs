use service_support::persistence::{check_mount, empty_directory_tree, mount_for, Persistence};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const USAGE: &str =
    "usage: guest-state <identity|status|prepare [--initialize]> (inside an Incus guest)";

fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (action, initialize) = match args.as_slice() {
        [action] if matches!(action.as_str(), "identity" | "status" | "prepare") => {
            (action.as_str(), false)
        }
        [action, flag] if action == "prepare" && flag == "--initialize" => ("prepare", true),
        _ => return Err(USAGE.into()),
    };
    if unsafe { libc::geteuid() } != 0 {
        return Err("run as root inside the guest".into());
    }
    let state = Persistence::load(Path::new("/etc/guest-state.json"))?;
    if state.instance_type == "host" {
        return Err("guest-state is guest-only".into());
    }
    if action == "identity" {
        println!(
            "{}",
            serde_json::json!({"project":state.project,"name":state.service})
        );
        return Ok(());
    }
    if initialize {
        initialize_volumes(&state)?;
    }
    check_mount(&state)?;
    if action == "prepare"
        && unsafe { libc::sethostname(state.service.as_ptr().cast(), state.service.len() as _) }
            != 0
    {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut hostname = [0u8; 256];
    if unsafe { libc::gethostname(hostname.as_mut_ptr().cast(), hostname.len()) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let name = hostname.split(|b| *b == 0).next().unwrap_or_default();
    if name != state.service.as_bytes() {
        return Err(
            "runtime hostname does not match the service identity; run guest-state prepare".into(),
        );
    }
    println!("{}: persistence and identity ready", state.service);
    Ok(())
}

fn initialize_volumes(state: &Persistence) -> Result<(), String> {
    // Check every role before writing any marker. A rejected secondary must not
    // leave a primary marker behind that ordinary startup would trust.
    let paths: Vec<PathBuf> = state
        .roles()
        .iter()
        .map(|role| PathBuf::from(format!("/{role}")))
        .collect();
    for path in &paths {
        let mount = mount_for(path, true)?;
        if fs::canonicalize(path).map_err(|e| e.to_string())? != *path
            || (state.instance_type == "virtual-machine" && mount.fs_type != "virtiofs")
            || !empty_directory_tree(path)?
        {
            return Err(format!("{}: initialization requires a correctly mounted volume containing only empty directories",path.display()));
        }
    }
    for (role, path) in state.roles().iter().zip(&paths) {
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.join(".incus-service-volume"))
            .map_err(|e| e.to_string())?;
        writeln!(
            marker,
            "{}:{}:{role}:{}-{role}",
            state.project, state.service, state.service
        )
        .map_err(|e| e.to_string())?;
        marker.sync_all().map_err(|e| e.to_string())?;
        fs::File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("guest-state: {error}");
        std::process::exit(1);
    }
}
