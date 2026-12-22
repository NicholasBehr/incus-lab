use service_manager::{gateway, host};
fn main() {
    // Set once, before starting workers or creating state.
    unsafe {
        libc::umask(0o077);
    }
    let mut argv = std::env::args();
    let path = argv.next().unwrap_or_default();
    let args = argv.collect::<Vec<_>>();
    let tool = std::path::Path::new(&path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let entry = match tool.as_ref() {
        "backup-gateway" => gateway::main,
        "backup-enroll-relay" => host::relay,
        "backup-bbr" => host::bbr,
        "backup-borg-supervisor" => host::supervise,
        _ => host::main,
    };
    if let Err(e) = entry(&args) {
        if tool == "backup-gateway"
            && e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
        {
            return;
        }
        eprintln!("{tool}: {e}");
        std::process::exit(1)
    }
}
