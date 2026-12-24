//! Signed release discovery and builds happen before taking the fleet lock.
//! Incus owns guest shutdown and autostart. The durable marker bridges a reboot.
use super::*;

const ENABLED: &str = "/etc/incus-automatic-host";
const PAUSED: &str = "/var/lib/incus-backup/automatic-paused";

pub(super) fn path() -> PathBuf {
    Path::new(ROOT).join("automatic.json")
}
fn enabled() -> Result<bool> {
    Ok(Path::new(ENABLED).try_exists()? && !Path::new(PAUSED).try_exists()?)
}
pub(in crate::gateway::machine) fn policy() -> Result<()> {
    let mode = if Path::new(PAUSED).try_exists()? {
        "paused"
    } else if enabled()? {
        "nightly after verified fleet backup"
    } else {
        "disabled"
    };
    println!("Automatic host upgrades  {mode}");
    Ok(())
}
pub(in crate::gateway::machine) fn set_paused(pause: bool) -> Result<()> {
    let marker = Path::new(PAUSED);
    if marker.try_exists()? != pause {
        if pause {
            fs::File::options()
                .write(true)
                .create_new(true)
                .open(marker)?
                .sync_all()?;
        } else {
            require(
                !busy()? && !Path::new("/var/lib/incus-backup/journals/.lifecycle").try_exists()?,
                "Resolve the pending lifecycle operation before resuming upgrades.",
            )?;
            approve(
                "Resume scheduled guest and host upgrades, including eligible overnight reboots?",
            )?;
            fs::remove_file(marker)?;
        }
        fs::File::open(marker.parent().unwrap())?.sync_all()?;
    }
    policy()?;
    println!(
        "Automatic guest upgrades  {}",
        if pause {
            "paused"
        } else if Path::new("/etc/incus-automatic-guests").try_exists()? {
            "per service policy"
        } else {
            "disabled"
        }
    );
    println!("Scheduled backups and operations already in progress are unchanged.");
    Ok(())
}
pub(super) fn pending() -> Result<()> {
    let state = value(path())?;
    println!(
        "Automatic operation {}  {}\nPrevious {}\nTarget {}\nInspect journalctl -u 'incus-host-auto@*' -u incus-host-resume",
        s(&state["id"])?, s(&state["phase"])?, s(&state["from"])?, s(&state["target"])?
    );
    Ok(())
}

// Only accept the known, benign dry-activation report for live switches.
// Unknown output or new unit changes are an operator decision.
fn recognized_plan(output: &str, reboot: bool) -> bool {
    let mut activation = false;
    for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line {
            "would activate the configuration..." if !activation => activation = true,
            "Not checking switch inhibitors (action = dry-activate)"
            | "would reload the following units: dbus-broker.service" => (),
            "would stop the following units: systemd-modules-load.service"
            | "would start the following units: systemd-modules-load.service"
                if reboot => {}
            _ => return false,
        }
    }
    activation
}
// A quiet dry activation alone does not prove remote access stays intact.
fn access_change(from: &Path, target: &Path) -> Result<Option<&'static str>> {
    fn contents(root: &Path, file: &str) -> Result<Option<Vec<u8>>> {
        let path = root.join(file);
        match fs::symlink_metadata(&path) {
            Ok(_) => Ok(Some(fs::read(path)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    for file in [
        "etc/ssh/sshd_config",
        "etc/sudoers",
        "etc/pam.d/sudo",
        "etc/pam.d/sshd",
        "etc/systemd/system/tailscaled.service",
        "etc/systemd/system/sshd.service",
        "etc/systemd/system/firewall.service",
        "etc/systemd/system/nftables.service",
        "etc/systemd/system/systemd-networkd.service",
        "etc/nftables.conf",
        "sw/bin/tailscale",
        "sw/bin/tailscaled",
    ] {
        if let (Ok(a), Ok(b)) = (
            from.join(file).canonicalize(),
            target.join(file).canonicalize(),
        ) {
            if a == b {
                continue;
            }
        }
        if contents(from, file)? != contents(target, file)? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

pub(in crate::gateway::machine) fn preview(from: &Path, target: &Path) -> Result<(bool, bool)> {
    let reboot = checks::compatible(from, target)?;
    let (code, out, err) = capture(
        Command::new(target.join("bin/switch-to-configuration")).arg("dry-activate"),
        b"",
        LARGE,
        120,
    )?;
    let report = format!("{}\n{}", text(out)?, text(err)?);
    println!("{report}");
    require(code == 0, "Host dry activation failed")?;
    let recognized = if !target
        .join("etc/systemd/system/incus-host-resume.service")
        .is_file()
    {
        println!("Independent review required. Target lacks automatic recovery support.");
        false
    } else if !recognized_plan(&report, reboot) {
        println!("Independent review required for unexpected activation changes.");
        false
    } else if let Some(path) = access_change(from, target)? {
        println!("Independent review required for administrative access changes in {path}.");
        false
    } else {
        true
    };
    Ok((reboot, recognized))
}
pub(super) fn review(from: &Path, target: &Path) -> Result<bool> {
    let (reboot, recognized) = preview(from, target)?;
    require(
        recognized,
        "Upgrade deferred. Review deploy host upgrade --trial --plan.",
    )?;
    Ok(reboot)
}
pub(super) fn plan(since: &str) -> Result<()> {
    valid("[1-9][0-9]{0,19}", since)?;
    if !enabled()? {
        return policy();
    }
    require(!busy()?, "Host transition pending")?;
    let from = current()?;
    let build_dir = tempfile::tempdir()?;
    let (target, rev) = release(&checks::host()?, None, &build_dir.path().join("result"))?;
    if target == from {
        println!("Running the verified host release. No activation required.");
        return Ok(());
    }
    checks::quiet()?;
    checks::system_health()?;
    let reboot = review(&from, &target)?;
    fs::create_dir_all(ROOT)?;
    fs::set_permissions(ROOT, fs::Permissions::from_mode(0o700))?;
    let id = random(16)?;
    let state = json!({"id":id,"machine":machine()?,"from":from,"target":target,"revision":rev,
        "boot":reboot,"boot_id":boot_id()?,"since":since});
    let plan = file(&id, "plan");
    save(&plan, &state)?;
    let result = checked(Command::new(RUNNER).args([
        "with-lock",
        "--wait",
        "--require-fleet",
        since,
        "--",
        BIN,
        "_machine",
        "automatic",
        &id,
    ]));
    let _ = fs::remove_file(plan);
    result?;
    if !reboot {
        require(
            value(file(&id, "json"))?["phase"] == "confirmed",
            "Host upgrade reverted. Inspect the operation record.",
        )?;
    } else {
        // Only reboot after the parent has durably closed the lifecycle lock.
        let state = load_auto(&id)?;
        require(
            state["phase"] == "rebooting",
            "Unexpected host operation state",
        )?;
        checked(Command::new("systemctl").arg("reboot"))?;
    }
    Ok(())
}

fn phase(state: &mut Value, phase: &str) -> Result<()> {
    state["phase"] = json!(phase);
    save(&path(), state)
}
fn load_auto(id: &str) -> Result<Value> {
    let state = value(path())?;
    require(
        state["id"] == id && state["machine"] == machine()?,
        "Wrong host or operation",
    )?;
    Ok(state)
}

pub(super) fn apply(id: &str) -> Result<()> {
    require(
        std::env::var("INCUS_FLEET_VERIFIED").as_deref() == Ok("1"),
        "A complete verified nightly backup is required",
    )?;
    let lock = fs::File::open(ROOT)?;
    lock.try_lock()?;
    require(!busy()? && enabled()?, "Automatic host upgrade blocked")?;
    let mut state = value(file(id, "plan"))?;
    let from = current()?;
    let target = PathBuf::from(s(&state["target"])?);
    require(
        state["machine"] == machine()?
            && state["id"] == id
            && state["boot_id"] == boot_id()?
            && from == Path::new(s(&state["from"])?)
            && from != target
            && fs::canonicalize(PROFILE)? == from,
        "Stale automatic host plan or unexpected system profile",
    )?;
    checks::quiet()?;
    checks::system_health()?;
    let reboot = review(&from, &target)?;
    require(state["boot"] == reboot, "Boot classification changed")?;
    state["guests"] = checks::guests()?;
    require(state["guests"] != json!({}), "No protected guests")?;
    remember(&state)?;
    symlink(&from, pin(id, "from"))?;
    symlink(&target, pin(id, "target"))?;
    println!("Automatic host operation {id}  {}", target.display());
    if !reboot {
        state["self_confirm"] = json!(true);
        state["scheduled"] = json!(true);
        store(&mut state, "prepared")?;
        return live(&mut state);
    }
    phase(&mut state, "staging")?;
    {
        select(&target)?;
        require(
            current()? == from
                && fs::canonicalize(PROFILE)? == target
                && same_inventory(&state["guests"], &checks::guests()?),
            "Host generation or guest identity changed before reboot",
        )?;
        phase(&mut state, "rebooting")
    }
}

// Incus owns run state. A changed identity or disk is a hard failure, whereas
// an application problem is reported without reversing a verified host change.
fn same_inventory(original: &Value, live: &Value) -> bool {
    let Some(mut rows) = original.as_object().cloned() else {
        return false;
    };
    for (name, guest) in &mut rows {
        guest["status"] = live[name]["status"].clone();
    }
    Value::Object(rows) == *live
}

fn verify(state: &mut Value, expected: &str) -> Result<()> {
    let system = Path::new(s(&state[expected])?);
    require(
        current()? == system && fs::canonicalize(PROFILE)? == system,
        "Unexpected running or boot system",
    )?;
    checks::system_health()?;
    let live = checks::guests()?;
    require(
        same_inventory(&state["guests"], &live),
        "Guest identity or disks changed",
    )?;
    report_guests(state, &live)?;
    archive(
        &path(),
        state,
        if expected == "target" {
            "confirmed"
        } else {
            "reverted"
        },
    )
}
pub(super) fn report_guests(state: &mut Value, live: &Value) -> Result<()> {
    let mut warnings = vec![];
    for (name, guest) in live.as_object().ok_or("Missing inventory")? {
        if guest["status"] != state["guests"][name]["status"] {
            warnings.push(format!("{name} changed run state to {}", guest["status"]));
        }
        if guest["status"] == "Running"
            && !capture(
                Command::new(crate::gateway::DEPLOY_BIN).args(["health", "prod", name]),
                b"",
                LARGE,
                20,
            )
            .is_ok_and(|(code, _, _)| code == 0)
        {
            warnings.push(format!("{name} failed application health checks"));
        }
    }
    for warning in &warnings {
        eprintln!("Review guest health: {warning}");
    }
    state["warnings"] = json!(warnings);
    Ok(())
}
fn dispatch_resume(id: &str, expected: &str) -> Result<()> {
    checked(
        Command::new(RUNNER)
            .env("INCUS_HOST_EXPECTED", expected)
            .args([
                "with-lock",
                "--wait",
                "--",
                BIN,
                "_machine",
                "auto-resume",
                id,
            ]),
    )
}

pub(super) fn boot() -> Result<()> {
    if !path().try_exists()? {
        return Ok(());
    }
    let state = value(path())?;
    if state["boot_id"] == boot_id()? {
        return Ok(());
    }
    require(
        state["phase"] == "rebooting"
            && state["machine"] == machine()?
            && current()? == Path::new(s(&state["target"])?),
        "Interrupted host operation. Inspect deploy host pending.",
    )?;
    // Network and Incus startup can lag systemd's active state.
    let started = Instant::now();
    while let Err(err) = checks::system_health().and_then(|_| checks::guests()) {
        if started.elapsed() > Duration::from_secs(180) {
            return Err(err);
        }
        thread::sleep(Duration::from_secs(5));
    }
    dispatch_resume(hexid(s(&state["id"])?, 32)?, "target")
}
pub(super) fn recover(action: &str, id: &str) -> Result<()> {
    let state = load_auto(id)?;
    let expected = match action {
        "confirm" => "target",
        "expire" => "from",
        _ => return Err("Only confirm or expire after inspecting automatic activation".into()),
    };
    require(
        current()? == Path::new(s(&state[expected])?),
        "Select the intended generation from the console first",
    )?;
    approve("Inspected the interrupted automatic upgrade and reconciled host and guest state?")?;
    dispatch_resume(id, expected)
}
pub(super) fn resume(id: &str) -> Result<()> {
    let mut state = load_auto(id)?;
    let expected = std::env::var("INCUS_HOST_EXPECTED")?;
    require(
        matches!(expected.as_str(), "target" | "from"),
        "Missing intended host generation",
    )?;
    if expected == "target" && state["boot"] == true {
        require(
            state["boot_id"] != boot_id()? && fs::canonicalize("/run/booted-system")? == current()?,
            "Boot into the staged target first",
        )?;
    }
    verify(&mut state, &expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_live_changes_are_eligible() {
        let dry = "would activate the configuration...\nwould reload the following units: dbus-broker.service";
        assert!(recognized_plan(dry, false));
        let modules =
            format!("{dry}\nwould start the following units: systemd-modules-load.service");
        assert!(recognized_plan(&modules, true));
        assert!(!recognized_plan(&modules, false));
        for bad in [
            "",
            "would stop the following units: incus.service",
            "would restart systemd",
            "would start the following units: foo.timer",
            "unexpected",
        ] {
            assert!(!recognized_plan(bad, false));
            if !bad.is_empty() {
                assert!(!recognized_plan(&format!("{dry}\n{bad}"), false));
                assert!(!recognized_plan(&format!("{dry}\n{bad}"), true));
            }
        }
    }
    #[test]
    fn administrative_change_requires_review_even_with_quiet_preview() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert!(access_change(a.path(), b.path()).unwrap().is_none());
        for dir in [&a, &b] {
            fs::create_dir(dir.path().join("etc")).unwrap();
            fs::write(dir.path().join("etc/sudoers"), "same").unwrap();
        }
        assert!(access_change(a.path(), b.path()).unwrap().is_none());
        fs::write(b.path().join("etc/sudoers"), "changed").unwrap();
        assert_eq!(
            access_change(a.path(), b.path()).unwrap(),
            Some("etc/sudoers")
        );
    }
    #[test]
    fn incus_owns_status_but_not_guest_identity_changes() {
        let old = json!({"app":{"uuid":"a","status":"Running","autostart":"true","disks":{"persist":"vol"}}});
        let mut live = old.clone();
        live["app"]["status"] = json!("Stopped");
        assert!(same_inventory(&old, &live));
        for key in ["uuid", "autostart", "disks"] {
            let mut replaced = live.clone();
            replaced["app"][key] = json!("changed");
            assert!(!same_inventory(&old, &replaced));
        }
        assert!(!same_inventory(&old, &json!({})));
    }
}
