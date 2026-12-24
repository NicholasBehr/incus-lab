use super::*;
use std::{os::unix::fs::symlink, thread, time::Instant};
pub(super) mod automatic;

const TRIAL: Duration = Duration::from_secs(300);
pub(super) fn pending_path() -> PathBuf {
    Path::new(ROOT).join("pending.json")
}
pub(super) fn busy() -> Result<bool> {
    Ok(pending_path().try_exists()? || automatic::path().try_exists()?)
}
fn file(id: &str, kind: &str) -> PathBuf {
    Path::new(ROOT).join(format!("{id}.{kind}"))
}
fn pin(id: &str, kind: &str) -> PathBuf {
    Path::new("/nix/var/nix/gcroots").join(format!("incus-host-{id}-{kind}"))
}
fn unit(id: &str) -> String {
    format!("incus-host-{id}")
}
fn boot_id() -> Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_owned())
}
fn load(id: &str) -> Result<Value> {
    let state = value(pending_path())?;
    require(
        state["id"] == id && state["machine"] == machine()?,
        "Stale operation or wrong machine",
    )?;
    Ok(state)
}
fn store(state: &mut Value, phase: &str) -> Result<()> {
    state["phase"] = json!(phase);
    save(&pending_path(), state)
}
fn finish(state: &mut Value, phase: &str) -> Result<()> {
    archive(&pending_path(), state, phase)
}
fn archive(path: &Path, state: &mut Value, phase: &str) -> Result<()> {
    let id = s(&state["id"])?.to_owned();
    state["phase"] = json!(phase);
    save(path, state)?;
    fs::rename(path, file(&id, "json"))?;
    fs::File::open(ROOT)?.sync_all()?;
    // Nix system generations retain the previous and selected systems. Keep
    // explicit pins until the transaction is durably complete.
    for kind in ["from", "target"] {
        fs::remove_file(pin(&id, kind))?;
    }
    Ok(())
}
fn check_system(state: &Value, running: &str, selected: &str) -> Result<()> {
    require(
        current()? == Path::new(s(&state[running])?)
            && fs::canonicalize(PROFILE)? == Path::new(s(&state[selected])?),
        "Host generation changed. Inspect system profiles and pending operation.",
    )?;
    require(
        checks::guests()? == state["guests"],
        "Guest identity, state or disks changed. Inspect before proceeding.",
    )
}
fn activate(path: &Path, mode: &str) -> Result<()> {
    checked(Command::new(path.join("bin/switch-to-configuration")).arg(mode))
}
fn select(path: &Path) -> Result<()> {
    checked(
        Command::new("nix-env")
            .args(["--profile", PROFILE, "--set"])
            .arg(path),
    )?;
    activate(path, "boot")
}

pub(super) fn pending() -> Result<()> {
    automatic::policy()?;
    if automatic::path().try_exists()? {
        return automatic::pending();
    }
    if !pending_path().try_exists()? {
        println!("No pending host operation.");
        return Ok(());
    }
    let v = value(pending_path())?;
    println!(
        "Operation {}   {}\nPrevious {}\nTarget {}\nInspect journalctl -u {}",
        s(&v["id"])?,
        s(&v["phase"])?,
        s(&v["from"])?,
        s(&v["target"])?,
        if v["scheduled"] == true {
            "'incus-host-auto@*'".into()
        } else {
            unit(s(&v["id"])?)
        }
    );
    let id = s(&v["id"])?;
    match s(&v["phase"])? {
        "trial" => println!("Run deploy host confirm {id} or deploy host expire {id} before the deadline."),
        "failed-restored" => println!("Previous system restored. Inspect the lifecycle marker and reconcile before resolving it and running deploy host expire {id}."),
        "validating" => println!("Checking host health for automatic confirmation."),
        _ => (),
    }
    Ok(())
}
fn dispatch(action: &str, id: &str) -> Command {
    let mut cmd = Command::new(RUNNER);
    cmd.args(["with-lock", "--", BIN, "_machine", action, id]);
    cmd
}
fn active(id: &str) -> Result<bool> {
    Ok(matches!(
        read(
            "systemctl",
            &[
                "show",
                "--property=ActiveState",
                "--value",
                &format!("{}.service", unit(id))
            ]
        )?
        .as_str(),
        "active" | "activating" | "deactivating"
    ))
}
fn await_result(id: &str, ready: bool) -> Result<()> {
    let start = Instant::now();
    let mut last = String::new();
    let mut update = Instant::now();
    loop {
        if file(id, "json").try_exists()? {
            let v = value(file(id, "json"))?;
            println!("Host operation {id}  {}", s(&v["phase"])?);
            return require(
                v["phase"] == "confirmed" || v["phase"] == "reverted",
                "Host change failed. Inspect the journal.",
            );
        }
        let v = match load(id) {
            Ok(v) => v,
            Err(_) if file(id, "json").try_exists()? => continue,
            Err(e) => return Err(e),
        };
        let phase = s(&v["phase"])?;
        if phase != last || update.elapsed() >= Duration::from_secs(10) {
            println!(
                "Host {phase}   {:.0}s elapsed",
                start.elapsed().as_secs_f64()
            );
            last = phase.to_owned();
            update = Instant::now();
        }
        if ready && (v["phase"] == "trial" || v["phase"] == "staged") {
            if v["phase"] == "trial" {
                println!("Reconnect independently within five minutes and run deploy host confirm {id}. To undo immediately use deploy host expire {id}.");
            } else {
                println!("Staged for the next boot. Arrange console access and run deploy host reboot {id}. After reboot run deploy host confirm {id}.");
            }
            return Ok(());
        }
        let running = active(id)?;
        if !running && file(id, "json").try_exists()? {
            continue;
        }
        require(running && start.elapsed()<Duration::from_secs(420),&format!("Inspect deploy host pending and journalctl -u {}. Reconcile interrupted operations explicitly.",unit(id)))?;
        thread::sleep(Duration::from_millis(500));
    }
}
pub(super) fn start(
    from: PathBuf,
    target: PathBuf,
    revision: String,
    boot: bool,
    guests: Value,
    self_confirm: bool,
) -> Result<()> {
    fs::create_dir_all(ROOT)?;
    fs::set_permissions(ROOT, fs::Permissions::from_mode(0o700))?;
    let lock = fs::File::open(ROOT)?;
    lock.try_lock()?;
    require(!busy()?, "A host operation is already pending")?;
    checks::quiet()?;
    let id = random(16)?;
    let state = json!({"id":id,"machine":machine()?,"from":from,"target":target,"revision":revision,
        "guests":guests,"boot":boot,"self_confirm":self_confirm,"boot_id":boot_id()?,"phase":"prepared"});
    check_system(&state, "from", "from")?;
    symlink(&from, pin(&id, "from"))?;
    symlink(&target, pin(&id, "target"))?;
    save(&pending_path(), &state)?;
    println!("Host operation {id}   journalctl -fu {}", unit(&id));
    io::stdout().flush()?;
    let apply = dispatch("apply", &id);
    checked(
        Command::new("systemd-run")
            .args([
                "--unit",
                &unit(&id),
                "--property=Type=exec",
                "--property=KillMode=control-group",
            ])
            .arg(apply.get_program())
            .args(apply.get_args()),
    )?;
    drop(lock);
    await_result(&id, true)
}
pub(super) fn signal(action: &str, id: &str) -> Result<()> {
    if automatic::path().try_exists()? {
        return automatic::recover(action, id);
    }
    let state = load(id)?;
    if state["phase"] == "trial" && active(id)? {
        require(
            matches!(action, "confirm" | "expire"),
            "Only confirm or expire a userspace trial",
        )?;
        require(
            state["boot_id"] == boot_id()?,
            "Unexpected restart during activation",
        )?;
        if action == "confirm" {
            check_system(&state, "target", "from")?;
        }
        // Accept only the first operator decision. The deadline still wins.
        let mut request = fs::File::options()
            .write(true)
            .create_new(true)
            .open(file(id, "decision"))?;
        request.write_all(action.as_bytes())?;
        request.sync_all()?;
        return await_result(id, false);
    }
    require(
        !active(id)?,
        "Operation still running. Check pending state.",
    )?;
    if action == "reboot" {
        require(
            state["phase"] == "staged" && state["boot_id"] == boot_id()?,
            "No staged system awaiting reboot",
        )?;
        approve(
            "Reboot this host and interrupt all its services now, with working console recovery?",
        )?;
    } else if action == "confirm" {
        require(
            matches!(s(&state["phase"])?, "rebooting" | "staged") && state["boot_id"] != boot_id()?,
            "No new boot to confirm",
        )?;
        check_system(&state, "target", "target")?;
        checks::doctor(None)?;
    } else {
        require(action == "expire", "Unknown host decision")?;
        check_system(&state, "from", "from").or_else(|_| check_system(&state, "from", "target"))?;
        approve("Inspected this interrupted operation and want to reselect the running previous generation?")?;
    }
    checked(&mut dispatch(action, id))
}

fn trial(state: &mut Value) -> Result<()> {
    let id = s(&state["id"])?.to_owned();
    let target = PathBuf::from(s(&state["target"])?);
    let started = Instant::now();
    // Both the timer and monotonic deadline are local to the host. The
    // locked worker owns all switches, including the fallback, so a timer
    // cannot race an in-progress commit or another lifecycle command.
    let timer = format!("{}-deadline", unit(&id));
    checked(Command::new("systemd-run").args([
        "--unit",
        &timer,
        "--on-active=300s",
        "--timer-property=AccuracySec=1s",
        BIN,
        "_machine",
        "timeout",
        &id,
    ]))?;
    store(state, "activating")?;
    activate(&target, "test")?;
    check_system(state, "target", "from")?;
    checks::doctor(Some(&id))?;
    if state["self_confirm"] == true {
        store(state, "validating")?;
        thread::sleep(Duration::from_secs(15));
    } else {
        store(state, "trial")?;
        loop {
            deadline(&id, started)?;
            if let Ok(decision) = fs::read_to_string(file(&id, "decision")) {
                match decision.as_str() {
                    "expire" => return Err("Trial declined".into()),
                    "confirm" => break,
                    _ => {}
                }
            }
            thread::sleep(Duration::from_millis(500));
        }
    }
    check_system(state, "target", "from")?;
    checks::doctor(Some(&id))?;
    deadline(&id, started)?;
    store(state, "committing")?;
    select(&target)?;
    check_system(state, "target", "target")?;
    checks::doctor(Some(&id))?;
    if state["self_confirm"] == true {
        automatic::report_guests(state, &checks::guests()?)?;
    }
    Ok(())
}
fn deadline(id: &str, started: Instant) -> Result<()> {
    require(
        started.elapsed() < TRIAL && !file(id, "timeout").try_exists()?,
        "Host trial expired",
    )
}
fn remember(state: &Value) -> Result<()> {
    let history = Path::new(ROOT).join("revisions.json");
    let mut revisions = if history.try_exists()? {
        value(&history)?
    } else {
        json!({})
    };
    revisions[s(&state["target"])?] = state["revision"].clone();
    save(&history, &revisions)
}
fn apply(state: &mut Value) -> Result<()> {
    let id = s(&state["id"])?.to_owned();
    require(
        state["phase"] == "prepared" && state["boot_id"] == boot_id()?,
        "Unexpected transaction state",
    )?;
    check_system(state, "from", "from")?;
    checks::quiet()?;
    checks::doctor(Some(&id))?;
    let from = PathBuf::from(s(&state["from"])?);
    let target = PathBuf::from(s(&state["target"])?);
    require(
        state["boot"] == checks::compatible(&from, &target)?,
        "Boot classification changed",
    )?;
    remember(state)?;
    if state["boot"] == true {
        store(state, "staging")?;
        select(&target)?;
        return store(state, "staged");
    }
    if state["self_confirm"] == true {
        require(
            !automatic::review(&from, &target)?,
            "Live eligibility changed",
        )?;
    }
    live(state)
}

// Both live triggers hold the backup exclusion until the new system or
// its fallback has been checked. Never switch a guest during host recovery.
fn live(state: &mut Value) -> Result<()> {
    let id = s(&state["id"])?.to_owned();
    let from = PathBuf::from(s(&state["from"])?);
    let outcome = trial(state);
    let _ = Command::new("systemctl")
        .args(["stop", &format!("{}-deadline.timer", unit(&id))])
        .status();
    if let Err(err) = outcome {
        eprintln!("Host trial failed ({err}). Restoring the previous generation.");
        state["failure"] = json!(err.to_string());
        let committing = state["phase"] == "committing";
        store(state, "reverting")?;
        if committing {
            select(&from)?;
        }
        activate(&from, "test")?;
        check_system(state, "from", "from")?;
        checks::doctor(Some(&id))?;
        if fs::read_to_string(file(&id, "decision")).as_deref().ok() != Some("expire") {
            store(state, "failed-restored")?;
            return Err(err);
        }
        return finish(state, "reverted");
    }
    finish(state, "confirmed")
}

pub(super) fn worker(args: &[&str]) -> Result<()> {
    match args {
        ["auto-plan", since] => return automatic::plan(since),
        ["auto-boot"] => return automatic::boot(),
        _ => {}
    }
    let [action, id] = args else {
        return Err("Invalid internal host worker".into());
    };
    if *action == "timeout" {
        hexid(id, 32)?;
        if pending_path().try_exists()? && value(pending_path())?["id"] == *id {
            fs::write(file(id, "timeout"), b"")?;
        }
        return Ok(());
    }
    let parent = fs::read_link(format!("/proc/{}/exe", unsafe { libc::getppid() }))?;
    require(
        parent
            .file_name()
            .is_some_and(|s| s == "backup-guests" || s == ".backup-guests-wrapped"),
        "Host changes require backup-guests with-lock",
    )?;
    if *action == "setup" {
        return setup_locked(id);
    }
    hexid(id, 32)?;
    match *action {
        "automatic" => return automatic::apply(id),
        "auto-resume" => return automatic::resume(id),
        _ => {}
    }
    let mut state = load(id)?;
    match *action {
        "apply" => apply(&mut state),
        "reboot" => {
            require(
                state["phase"] == "staged" && state["boot_id"] == boot_id()?,
                "No staged boot",
            )?;
            check_system(&state, "from", "target")?;
            checks::quiet()?;
            checks::doctor(Some(id))?;
            store(&mut state, "rebooting")?;
            checked(Command::new("systemd-run").args([
                "--on-active=5s",
                "--timer-property=AccuracySec=1s",
                "/run/current-system/sw/bin/systemctl",
                "reboot",
            ]))
        }
        "confirm" => {
            require(
                matches!(s(&state["phase"])?, "rebooting" | "staged")
                    && state["boot_id"] != boot_id()?,
                "Restart required",
            )?;
            check_system(&state, "target", "target")?;
            checks::doctor(Some(id))?;
            finish(&mut state, "confirmed")
        }
        "expire" => {
            check_system(&state, "from", "from")
                .or_else(|_| check_system(&state, "from", "target"))?;
            checks::doctor(Some(id))?;
            select(Path::new(s(&state["from"])?))?;
            finish(&mut state, "reverted")
        }
        _ => Err("Invalid internal host action".into()),
    }
}
