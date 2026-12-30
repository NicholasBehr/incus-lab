//! Single-deployment disposable integration fixture. No production backend.
use super::*;

const IMAGE: &str = "46480fd5934c5511d64213a1dd04452b4abb5ac056d25fc1026581ac5c0adac8";

pub(crate) fn fingerprint() -> Result<()> {
    let mut hash = Sha256::new();
    for key in ["INCUS_TEST_METADATA", "INCUS_TEST_ROOTFS"] {
        std::io::copy(&mut File::open(std::env::var(key)?)?, &mut hash)?;
    }
    if format!("{:x}", hash.finalize()) != IMAGE {
        return Err("unexpected reference image".into());
    }
    Ok(())
}

fn create(
    root: &Path,
    trust: &Trust,
    generation: u64,
    action: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let host = root.join("host");
    let lock = File::open(&host)?;
    lock.try_lock()?;
    if host.join("pending").try_exists()? || host.join("completed").try_exists()? {
        return Err("reservation already attempted".into());
    }
    let report = cycle(root, trust.plan)?;
    let id = trust.deployment;
    if report.generation != generation
        || report.decisions.get(id).map(String::as_str) != Some("create-plan")
    {
        return Err("stale or unauthorized creation".into());
    }
    let cache: Applied = serde_json::from_slice(&read(&host.join("applied"), 16 * 1024 * 1024)?)?;
    let bytes = cache.records.get(id).ok_or("grant missing")?.as_bytes();
    let grant = validate(&host, trust, bytes)?;
    if grant.operation != "reservation-1"
        || grant.repository != "synthetic-repo"
        || grant.credential.is_none()
    {
        return Err("wrong reservation".into());
    }
    let journal = serde_json::json!({"deployment":id,"generation":generation,"grant":digest(bytes),
        "operation":grant.operation,"installation":trust.installation,"image":IMAGE});
    save(&host, "pending", &serde_json::to_vec(&journal)?)?;
    save(&host, "status.json", br#"{"status":"pending"}"#)?;
    action()?;
    fs::rename(host.join("pending"), host.join("completed"))?;
    lock.sync_all()?;
    save(&host, "status.json", br#"{"status":"completed"}"#)?;
    Ok(())
}

pub(super) fn check_guards(root: &Path, trust: &Trust) -> Result<()> {
    let host = root.join("host");
    let generation = cycle(root, trust.plan)?.generation;
    let forbidden = || -> Result<()> { panic!("unexpected mutation") };
    let lock = File::open(&host)?;
    lock.try_lock()?;
    assert!(create(root, trust, generation, forbidden).is_err());
    drop(lock);
    assert!(create(root, trust, generation - 1, forbidden).is_err());
    for state in [
        "history-without-instance",
        "running",
        "interrupted",
        "unknown",
    ] {
        observation(&host, state)?;
        assert!(create(root, trust, generation, forbidden).is_err());
    }
    observation(&host, "reserved-empty")?;
    assert!(create(root, trust, generation, || Err(
        "injected interruption".into()
    ))
    .is_err());
    assert!(host.join("pending").is_file());
    assert_eq!(
        fs::read(host.join("status.json"))?,
        br#"{"status":"pending"}"#
    );
    assert!(create(root, trust, generation, forbidden).is_err());
    // Simulate an operator resolving the injected failure in the empty fixture.
    fs::rename(host.join("pending"), host.join("inspected"))?;
    create(root, trust, generation, || Ok(()))?;
    assert_eq!(
        fs::read(host.join("status.json"))?,
        br#"{"status":"completed"}"#
    );
    assert!(create(root, trust, generation, forbidden).is_err());
    println!("Lifecycle lock, stale plan, history, interruption and duplicate guards passed.");
    Ok(())
}

fn incus(args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("incus")
        .args(["--project", "test"])
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(format!("incus {args:?}: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(out.stdout)
}

fn wait(mut probe: impl FnMut() -> Result<()>) -> Result<()> {
    let start = Instant::now();
    loop {
        match probe() {
            Ok(()) => return Ok(()),
            Err(e) if start.elapsed() > Duration::from_secs(45) => return Err(e),
            _ => std::thread::sleep(Duration::from_secs(1)),
        }
    }
}

fn guest(name: &str, args: &[&str]) -> Result<Vec<u8>> {
    incus(&[&["exec", name, "--"][..], args].concat())
}

fn healthy(name: &str, marker: &str) -> Result<()> {
    wait(|| {
        guest(name, &["guest-state", "status"])?;
        let body = guest(
            name,
            &["curl", "-fsS", "--max-time", "2", "http://127.0.0.1:8080/"],
        )?;
        if body != marker.as_bytes() {
            return Err("wrong recovery data".into());
        }
        Ok(())
    })
}

const POOL: &str = "lab-test:fast";
struct StagedRoot(String);
fn stage(name: &str) -> Result<StagedRoot> {
    incus(&[
        "init",
        &format!("lab-test:{IMAGE}"),
        name,
        "--no-profiles",
        "--storage",
        "fast",
        "-d",
        "root,size=4GiB",
        "-c",
        "limits.cpu=1",
        "-c",
        "limits.memory=1GiB",
        "-c",
        "security.privileged=false",
        "-c",
        "security.nesting=false",
        "-c",
        "boot.autostart=false",
        "-c",
        "user.service.project=test",
        "-c",
        "user.service.kind=reference-container",
    ])?;
    Ok(StagedRoot(name.into()))
}
fn boot(staged: StagedRoot, vol: &str) -> Result<()> {
    let name = staged.0.as_str();
    incus(&[
        "config",
        "device",
        "add",
        name,
        "persist",
        "disk",
        "pool=fast",
        &format!("source={vol}"),
        "path=/persist",
    ])?;
    let list: Vec<serde_json::Value> = serde_json::from_slice(&incus(&[
        "list",
        "lab-test:",
        name.trim_start_matches("lab-test:"),
        "--format",
        "json",
    ])?)?;
    let obj = list
        .iter()
        .find(|v| v["name"] == name.trim_start_matches("lab-test:"))
        .ok_or("instance missing")?;
    let devices = obj["expanded_devices"].as_object().ok_or("no devices")?;
    if devices.len() != 2
        || devices.values().any(|d| d["type"] != "disk")
        || obj["config"]["volatile.base_image"] != IMAGE
        || obj["expanded_devices"]["persist"]["source"] != vol
        || obj["expanded_devices"]["persist"]["path"] != "/persist"
        || obj["expanded_devices"]["persist"]["pool"] != "fast"
    {
        return Err("unexpected image or devices".into());
    }
    incus(&["start", name])?;
    wait(|| guest(name, &["guest-state", "identity"]).map(|_| ()))
}

pub(super) fn live(root: &Path, trust: &Trust) -> Result<()> {
    let id = format!("lc-{}", &trust.installation[..10]);
    let name = format!("lab-test:{id}");
    let recovery = format!("{name}-restore");
    let vol = format!("{id}-persist");
    let copy = format!("{id}-copy");
    let restored = format!("{id}-restored");
    eprintln!("Test prefix {id}");
    let remotes = String::from_utf8(incus(&["remote", "list", "--format", "csv"])?)?;
    if !remotes
        .lines()
        .any(|s| s.starts_with("lab-test,https://incus-lab.dorper-shade.ts.net:443,incus,tls,"))
    {
        return Err("unexpected test remote".into());
    }
    incus(&["project", "show", "lab-test:test"])?;
    let denied =
        incus(&["project", "show", "lab-test:prod"]).expect_err("requires test-only credentials");
    if !denied
        .to_string()
        .contains("does not have permission for project \"prod\"")
    {
        return Err(denied);
    }
    let facts = serde_json::json!({"reference":{"repository":"synthetic-repo","operation":"reservation-1","state":"reserved-empty"}});
    save(
        &root.join("host"),
        "local.json",
        &serde_json::to_vec(&facts)?,
    )?;
    let generation = tick(root, trust.plan)?.generation;
    create(root, trust, generation, || {
        for args in [
            vec!["list", "lab-test:", "--format", "json"],
            vec!["storage", "volume", "list", POOL, "--format", "json"],
        ] {
            if String::from_utf8(incus(&args)?)?.contains(&id) {
                return Err("test prefix collision".into());
            }
        }
        incus(&[
            "storage",
            "volume",
            "create",
            POOL,
            &vol,
            "--type",
            "filesystem",
            "zfs.block_mode=false",
            "size=1GiB",
        ])?;
        boot(stage(&name)?, &vol)?;
        guest(&name, &["guest-state", "prepare", "--initialize"])?;
        guest(&name, &["mkdir", "-p", "/persist/state"])?;
        run(
            Command::new("incus").args([
                "--project",
                "test",
                "exec",
                &name,
                "--mode",
                "non-interactive",
                "--",
                "tee",
                "/persist/state/index.html",
            ]),
            id.as_bytes(),
        )?;
        incus(&["restart", &name, "--timeout", "90"])?;
        healthy(&name, &id)?;
        eprintln!("Offline HTTP and persistence passed. Capturing stopped snapshot.");
        incus(&["stop", &name, "--timeout", "90"])?;
        incus(&[
            "storage",
            "volume",
            "snapshot",
            "create",
            POOL,
            &vol,
            "initial",
            "--no-expiry",
        ])?;
        incus(&["start", &name])?;
        healthy(&name, &id)?;
        incus(&[
            "storage",
            "volume",
            "copy",
            &format!("{POOL}/{vol}/initial"),
            &format!("{POOL}/{copy}"),
        ])?;
        incus(&[
            "storage",
            "volume",
            "export",
            POOL,
            &copy,
            root.join("volume.tar").to_str().ok_or("path")?,
            "--compression",
            "none",
            "--volume-only",
        ])?;
        let (staged, pair) = std::thread::scope(|scope| -> Result<_> {
            let staging = scope.spawn(|| stage(&recovery).map_err(|e| e.to_string()));
            let pair = archive::backup(root)?;
            let staged = staging.join().map_err(|_| "root staging panicked")??;
            Ok((staged, pair))
        })?;
        pair.restore(staged, &restored)?;
        healthy(&recovery, &id)?;
        healthy(&name, &id)?;
        println!("Recovered exact HTTP payload on a second fenced root. Original remains healthy.");
        Ok(())
    })
}

mod archive {
    use super::*;
    // Only successful verification can construct this single-use capability.
    pub(super) struct VerifiedPair(std::path::PathBuf);
    impl VerifiedPair {
        pub(super) fn restore(self, staged: StagedRoot, volume: &str) -> Result<()> {
            incus(&[
                "storage",
                "volume",
                "import",
                POOL,
                self.0.to_str().ok_or("path")?,
                volume,
            ])?;
            boot(staged, volume)
        }
    }
    pub(super) fn backup(root: &Path) -> Result<VerifiedPair> {
        let restore = root.join("restore");
        fs::create_dir(&restore)?;
        let borg = |dir: &Path, args: &[&str]| -> Result<()> {
            let status = Command::new("borg")
                .current_dir(dir)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").ok_or("missing PATH")?)
                .env("HOME", root)
                .env("BORG_PASSPHRASE", "synthetic-disposable-only")
                .args(args)
                .status()?;
            if !status.success() {
                return Err(format!("borg {args:?} failed").into());
            }
            Ok(())
        };
        borg(root, &["init", "--encryption=repokey-blake2", "./repo"])?;
        fs::copy(std::env::var("INCUS_TEST_METADATA")?, root.join("metadata"))?;
        fs::copy(std::env::var("INCUS_TEST_ROOTFS")?, root.join("rootfs"))?;
        borg(root, &["create", "./repo::image", "metadata", "rootfs"])?;
        borg(&restore, &["extract", "../repo::image"])?;
        let mut hash = Sha256::new();
        for file in ["metadata", "rootfs"] {
            std::io::copy(&mut File::open(restore.join(file))?, &mut hash)?;
        }
        if format!("{:x}", hash.finalize()) != IMAGE {
            return Err("archived image mismatch".into());
        }
        fs::write(root.join("fingerprint"), IMAGE)?;
        borg(
            root,
            &["create", "./repo::point", "volume.tar", "fingerprint"],
        )?;
        borg(root, &["check", "--verify-data", "./repo"])?;
        borg(&restore, &["extract", "../repo::point"])?;
        if fs::read_to_string(restore.join("fingerprint"))? != IMAGE {
            return Err("mismatched recovery pair".into());
        }
        Ok(VerifiedPair(restore.join("volume.tar")))
    }
}
