//! Local test host. Inputs are staged artifacts, a direct SFTP server and
//! synthetic observations. The ordinary host commands never mutate Incus.
pub(crate) mod executor;
use super::*;
use std::io::Read;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    if !path.symlink_metadata()?.is_file() {
        return Err("expected regular input".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("oversize input".into());
    }
    Ok(bytes)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    body: String,
    signature: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fleet {
    schema: u32,
    project: String,
    valid_until: u64,
    hosts: Vec<Scope>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    host: String,
    installation: String,
    heads: Vec<index::Head>,
}

fn approval(host: &Path, artifact: &Path, snapshot: &index::Index) -> Result<()> {
    let proof: Proof =
        serde_json::from_slice(&read(&artifact.join("_approval.json"), 6 * LIMIT + 8192)?)?;
    if proof.body.len() > LIMIT || proof.signature.len() > 4096 {
        return Err("invalid proof size".into());
    }
    let mut sig = tempfile::NamedTempFile::new_in(host)?;
    sig.write_all(proof.signature.as_bytes())?;
    run(
        tool("ssh-keygen")?
            .current_dir(host)
            .args([
                "-Y",
                "verify",
                "-I",
                "approver",
                "-f",
                "approval-allowed",
                "-n",
                "incus-lab-provisioning-approval-v1",
                "-s",
            ])
            .arg(sig.path()),
        proof.body.as_bytes(),
    )?;
    let fleet: Fleet = serde_json::from_str(&proof.body)?;
    let matches: Vec<_> = fleet
        .hosts
        .iter()
        .filter(|h| h.host == snapshot.host || h.installation == snapshot.installation)
        .collect();
    if fleet.schema != 1
        || fleet.project != "test"
        || fleet.valid_until < snapshot.expires
        || matches.len() != 1
        || matches[0].host != snapshot.host
        || matches[0].installation != snapshot.installation
        || serde_json::to_vec(&matches[0].heads)? != serde_json::to_vec(&snapshot.heads)?
    {
        return Err("index exceeds independent approval".into());
    }
    Ok(())
}

fn latest(inbox: &Path) -> Result<u64> {
    let mut highest = None;
    for entry in fs::read_dir(inbox)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(number) = name
            .to_str()
            .and_then(|s| s.strip_prefix("test-provision-index-"))
        else {
            continue;
        };
        let n = number.parse::<u64>()?;
        if n == 0 || n.to_string() != number || !entry.file_type()?.is_dir() {
            return Err("invalid artifact directory".into());
        }
        highest = Some(highest.map_or(n, |v: u64| v.max(n)));
    }
    highest.ok_or_else(|| "no published index".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    repository: String,
    operation: String,
    state: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Applied {
    generation: u64,
    // Exact encrypted envelopes only. No plaintext credentials in state or reports.
    records: Map<String>,
}

#[derive(Serialize, Deserialize)]
struct Report {
    generation: u64,
    decisions: Map<String>,
}

fn cycle(root: &Path, plan: &Host) -> Result<Report> {
    if plan.project != "test" || plan.schema != 1 {
        return Err("test inventory required".into());
    }
    let host = root.join("host");
    let inbox = root.join("inbox");
    let generation = latest(&inbox)?;
    let dir = inbox.join(format!("test-provision-index-{generation}"));
    let raw = read(&dir.join(format!("{}.json", plan.id)), LIMIT)?;
    let recipient = run(
        tool("age-keygen")?
            .current_dir(&host)
            .args(["-y", "identity"]),
        b"",
    )?;
    let installation = digest(std::str::from_utf8(&recipient)?.trim().as_bytes());
    let trust = Trust {
        plan,
        installation,
        deployment: "",
    };
    let signed = index::verify(&host, &trust, &raw)?;
    if signed.generation != generation {
        return Err("run number mismatch".into());
    }
    approval(&host, &dir, &signed)?;
    let snapshot = index::checkpoint(&host, &trust, &raw, now()?)?;
    let previous = read(&host.join("applied"), 16 * 1024 * 1024)?;
    let mut applied: Applied = serde_json::from_slice(&previous)?;
    if applied.generation > generation
        || applied
            .records
            .keys()
            .any(|id| !snapshot.heads.iter().any(|h| &h.deployment == id))
    {
        return Err("lost deployment history".into());
    }
    let local: Map<Observation> = serde_json::from_slice(&read(&host.join("local.json"), LIMIT)?)?;
    let mut decisions: Map<String> = plan
        .guests
        .keys()
        .map(|id| (id.clone(), "await-grant".into()))
        .collect();
    let mut repos = std::collections::BTreeSet::new();
    for head in &snapshot.heads {
        let id = &head.deployment;
        // Only IDs from the validated Nix inventory can reach the SFTP command.
        if !plan.guests.contains_key(id) {
            return Err("unknown stream, preserve for review".into());
        }
        let stream = Trust {
            plan,
            installation: trust.installation.clone(),
            deployment: id,
        };
        let prior = applied
            .records
            .get(id)
            .map_or(b"unassigned".as_slice(), |s| s.as_bytes());
        let (bytes, r) = catch_up(&host, &stream, head, prior, &format!("{id}/"))?;
        if !repos.insert(r.repository.clone()) {
            return Err("shared repository".into());
        }
        let decision = if r.credential.is_none() {
            "withdrawn"
        } else {
            match local.get(id) {
                Some(obs) if obs.repository == r.repository && obs.operation == r.operation => {
                    match obs.state.as_str() {
                        "reserved-empty" => "create-plan",
                        "running" => "current",
                        "history-without-instance" => "recover",
                        "interrupted" => "inspect",
                        _ => "review",
                    }
                }
                _ => "review",
            }
        };
        decisions.insert(id.clone(), decision.into());
        applied
            .records
            .insert(id.clone(), String::from_utf8(bytes)?);
    }
    for id in local.keys() {
        if !applied.records.contains_key(id) {
            decisions.insert(id.clone(), "orphan-review".into());
        }
    }
    applied.generation = generation;
    let encoded = serde_json::to_vec(&applied)?;
    if encoded.len() > 16 * 1024 * 1024
        || latest(&inbox)? != generation
        || !(snapshot.issued..snapshot.expires).contains(&now()?)
    {
        return Err("state too large or index superseded".into());
    }
    if previous != encoded {
        save(&host, "applied", &encoded)?;
    }
    Ok(Report {
        generation,
        decisions,
    })
}

// File locks are released on crash. Hints carry no URLs, generations or commands.
fn tick(root: &Path, plan: &Host) -> Result<Report> {
    let host = root.join("host");
    let lock = File::open(&host)?;
    lock.try_lock()?;
    save(&host, "status.json", br#"{"status":"checking"}"#)?;
    match cycle(root, plan) {
        Ok(report) => {
            save(&host, "status.json", &serde_json::to_vec(&report)?)?;
            Ok(report)
        }
        Err(e) => {
            save(&host, "status.json", br#"{"status":"blocked"}"#)?;
            Err(e)
        }
    }
}

fn wake(root: &Path) -> Option<SystemTime> {
    // Only the timestamp is a hint. Never interpret event payloads as commands.
    fs::metadata(root.join("wake"))
        .and_then(|m| m.modified())
        .ok()
}

fn due(elapsed: Duration, changed: bool) -> bool {
    elapsed >= Duration::from_secs(300) || (changed && elapsed >= Duration::from_secs(5))
}

pub(crate) fn serve(hosts: &Map<Host>, once: bool) -> Result<()> {
    let root = std::env::current_dir()?;
    let id = fs::read_to_string(root.join("host/id"))?;
    let plan = hosts.get(id.trim()).ok_or("unknown test host")?;
    loop {
        let observed = wake(&root);
        match tick(&root, plan) {
            Ok(report) => println!("{}", serde_json::to_string(&report)?),
            Err(e) if once => return Err(e),
            Err(e) => eprintln!("Reconciliation deferred: {e}"),
        }
        if once {
            return Ok(());
        }
        let start = Instant::now();
        while !due(start.elapsed(), wake(&root) != observed) {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[test]
fn timer_survives_missing_hints_and_limits_bursts() {
    assert!(!due(Duration::from_secs(4), true));
    assert!(due(Duration::from_secs(5), true));
    assert!(!due(Duration::from_secs(299), false));
    assert!(due(Duration::from_secs(300), false));
}

fn exercise_loop(root: &Path) -> Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--host-loop")
        .current_dir(root)
        .stdout(Stdio::null())
        .spawn()?;
    let result = (|| -> Result<()> {
        for expected in ["current", "recover"] {
            let start = Instant::now();
            loop {
                if child.try_wait()?.is_some() || start.elapsed() > Duration::from_secs(20) {
                    return Err("host loop failed to converge".into());
                }
                let bytes = fs::read(root.join("host/status.json"))?;
                if let Ok(report) = serde_json::from_slice::<Report>(&bytes) {
                    if report.decisions["archive"] == expected {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if expected == "current" {
                observation(&root.join("host"), "history-without-instance")?;
                fs::write(root.join("wake"), b"untrusted hint")?;
            }
        }
        Ok(())
    })();
    let _ = child.kill();
    child.wait()?;
    result
}

fn observation(host: &Path, state: &str) -> Result<()> {
    let facts = serde_json::json!({"archive":{
        "operation":"reservation-1","repository":"synthetic-repo","state":state
    }});
    save(host, "local.json", &serde_json::to_vec(&facts)?)
}

// Feed an actual local publisher output to a separate host process using the
// same entry points as a long-running test installation.
pub(super) fn rehearse(
    source: &Path,
    trust: &Trust,
    output: &Path,
    approver: &Path,
    publisher: &Path,
    admin: &Path,
) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let host = root.join("host");
    let inbox = root.join("inbox");
    let dir = inbox.join("test-provision-index-42");
    fs::create_dir_all(&dir)?;
    fs::create_dir(&host)?;
    for name in ["allowed", "index-allowed", "identity"] {
        fs::copy(source.join(name), host.join(name))?;
    }
    fs::write(host.join("id"), &trust.plan.id)?;
    fs::write(
        host.join("approval-allowed"),
        format!(
            "approver {}",
            fs::read_to_string(approver.join("signer.pub"))?
        ),
    )?;
    for name in ["vm.json", "_approval.json"] {
        fs::copy(output.join(name), dir.join(name))?;
    }
    let signed = fs::read(dir.join("vm.json"))?;
    save(
        &host,
        "seen",
        format!("bootstrap:{}", digest(&signed)).as_bytes(),
    )?;
    save(&host, "applied", br#"{"generation":0,"records":{}}"#)?;
    let stream = root.join("box").join(trust.deployment).join("1");
    fs::create_dir_all(&stream)?;
    fs::copy(source.join("../box/1/record"), stream.join("record"))?;
    if trust.deployment == "reference" {
        let path = temp.keep();
        eprintln!("Durable test state: {}", path.display());
        return executor::live(&path, trust);
    }
    observation(&host, "reserved-empty")?;
    executor::check_guards(root, trust)?;
    let command = || {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.current_dir(root).arg("--host-once");
        cmd
    };
    let restart = || -> Result<Report> { Ok(serde_json::from_slice(&run(&mut command(), b"")?)?) };
    let report = restart()?;
    if report.decisions["archive"] != "create-plan" || report.decisions["events"] != "await-grant" {
        return Err("incorrect boot plan".into());
    }
    let old = fs::read(host.join("applied"))?;
    let lock = File::open(&host)?;
    lock.try_lock()?;
    if restart().is_ok() {
        return Err("concurrent reconciliation allowed".into());
    }
    drop(lock);
    observation(&host, "running")?;
    exercise_loop(root)?;
    println!("Autonomous startup and coalesced wake-up passed.");
    if restart()?.decisions["archive"] != "recover" || fs::read(host.join("applied"))? != old {
        return Err("history or restart handling failed".into());
    }
    // Check independent approval even when the renewal signature is valid.
    let mut changed = index::verify(&host, trust, &signed)?;
    changed.generation = 43;
    changed.heads[0].digest = digest(b"altered");
    let later = inbox.join("test-provision-index-43");
    fs::create_dir(&later)?;
    fs::copy(dir.join("_approval.json"), later.join("_approval.json"))?;
    fs::write(later.join("vm.json"), index::sign(publisher, &changed)?)?;
    if restart().is_ok() || fs::read(host.join("seen"))? != signed {
        return Err("over-broad renewal accepted".into());
    }
    // Correct the staged fixture and simulate a valid withdrawal with storage lag.
    let first = fs::read(stream.join("record"))?;
    let mut withdrawal = open(&host, &first)?;
    withdrawal.previous = digest(&first);
    withdrawal.sequence = 2;
    withdrawal.credential = None;
    withdrawal.operation = "withdrawal-2".into();
    let recipient = run(
        tool("age-keygen")?
            .current_dir(&host)
            .args(["-y", "identity"]),
        b"",
    )?;
    let bytes = seal(admin, std::str::from_utf8(&recipient)?.trim(), &withdrawal)?;
    changed.heads[0].digest = digest(&bytes);
    changed.heads[0].sequence = 2;
    let body = serde_json::to_string(
        &serde_json::json!({"schema":1,"project":"test","valid_until":changed.expires,
        "hosts":[{"host":changed.host,"installation":changed.installation,"heads":changed.heads}]}),
    )?;
    let signature = run(
        tool("ssh-keygen")?.current_dir(approver).args([
            "-Y",
            "sign",
            "-n",
            "incus-lab-provisioning-approval-v1",
            "-f",
            "signer",
            "-",
        ]),
        body.as_bytes(),
    )?;
    fs::write(
        later.join("_approval.json"),
        serde_json::to_vec(
            &serde_json::json!({"body":body,"signature":String::from_utf8(signature)?}),
        )?,
    )?;
    let newer = index::sign(publisher, &changed)?;
    fs::write(later.join("vm.json"), &newer)?;
    if restart().is_ok()
        || fs::read(host.join("seen"))? != newer
        || fs::read(host.join("applied"))? != old
    {
        return Err("storage lag lost checkpoint".into());
    }
    fs::rename(&later, root.join("offline"))?;
    if restart().is_ok() {
        return Err("rolled back after restart".into());
    }
    fs::rename(root.join("offline"), &later)?;
    fs::create_dir(root.join("box/archive/2"))?;
    fs::write(root.join("box/archive/2/record"), bytes)?;
    if restart()?.decisions["archive"] != "withdrawn" {
        return Err("missed withdrawal".into());
    }
    println!("Host boot, exclusive reconciliation, restart, recovery planning, approval checks and withdrawal retry passed.");
    Ok(())
}
