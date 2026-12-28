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
    if action == "prepare" && state.secondary && !initialize {
        migrate_marker(&state)?;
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

// Only the isolated, manually approved root trial may adopt a legacy marker.
// The host checks the ZFS GUID before and after the Incus rename.
fn migrate_marker(state: &Persistence) -> Result<(), String> {
    use service_support::persistence::{check_volume, guest_value};
    use std::os::unix::fs::MetadataExt;
    if state.instance_type != "container" || state.identity_client.is_none() {
        return Ok(());
    }
    check_volume(state, "persist")?;
    let dir = Path::new("/data");
    let mount = mount_for(dir, true)?;
    let path = dir.join(".incus-service-volume");
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 512 {
        return Err("invalid data marker".into());
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut file, &mut text).map_err(|e| e.to_string())?;
    let (project, name) = (&state.project, &state.service);
    if text != format!("{project}:{name}:persist-data:{name}-persist-data\n") {
        return Ok(());
    }
    if meta.uid() != 0
        || meta.nlink() != 1
        || mount.fs_type != "zfs"
        || mount.root != Path::new("/")
        || !mount
            .source
            .ends_with(&format!("/custom/{project}_{name}-data"))
        || fs::read_dir("/sys/class/net")
            .map_err(|e| e.to_string())?
            .any(|e| e.is_err() || e.unwrap().file_name() != "lo")
        || guest_value(
            state.identity_client.as_ref().unwrap(),
            "config/user.service.isolation",
        )?
        .is_empty()
    {
        return Err(
            "legacy data marker requires an isolated upgrade on its renamed filesystem".into(),
        );
    }
    let tmp = dir.join(".incus-service-volume.new");
    let write = || -> std::io::Result<()> {
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        writeln!(out, "{project}:{name}:data:{name}-data")?;
        out.sync_all()?;
        fs::rename(tmp, path)?;
        fs::File::open(dir)?.sync_all()
    };
    write().map_err(|e| e.to_string())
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
