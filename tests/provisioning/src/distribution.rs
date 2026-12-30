//! Local protocol rehearsal only. SFTP uses a direct child process, no SSH connection.
pub(super) mod agent;
mod index;
use super::{Host, Map};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const NS: &str = "incus-lab-provisioning-v1";
const LIMIT: usize = 128 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    ciphertext: String,
    signature: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    project: String,
    host: String,
    installation: String,
    sequence: u64,
    previous: String,
    deployment: String,
    service: String,
    protected: Vec<String>,
    repository: String,
    operation: String,
    escrow: String,
    writer: String,
    // A withdrawal carries no credentials and never implies deletion.
    credential: Option<String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn tool(name: &str) -> Result<Command> {
    let path = match name {
        "age" | "age-keygen" => Path::new(option_env!("DEMO_AGE").ok_or("missing age")?).join(name),
        _ => Path::new(option_env!("DEMO_OPENSSH").ok_or("missing OpenSSH")?)
            .join("bin")
            .join(name),
    };
    let mut cmd = Command::new(path);
    cmd.env_remove("SSH_AUTH_SOCK");
    Ok(cmd)
}

fn run(cmd: &mut Command, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(input);
    let out = child.wait_with_output()?;
    sent?;
    if !out.status.success() {
        return Err(format!("{} rejected operation", cmd.get_program().to_string_lossy()).into());
    }
    Ok(out.stdout)
}

fn sftp(dir: &Path, reader: bool, batch: &str) -> Result<()> {
    let server = option_env!("DEMO_OPENSSH").ok_or("missing OpenSSH")?;
    let mode = if reader { "-R" } else { "" };
    let direct = format!("{server}/libexec/sftp-server -d ../box {mode}");
    run(
        tool("sftp")?
            .current_dir(dir)
            .args(["-q", "-b", "-", "-D", &direct]),
        batch.as_bytes(),
    )?;
    Ok(())
}

fn publish(admin: &Path, seq: u64, bytes: &[u8]) -> Result<()> {
    if bytes.len() > LIMIT {
        return Err("oversized envelope".into());
    }
    fs::write(admin.join("out"), bytes)?;
    // mkdir claims this sequence. A collision or partial publication needs review.
    sftp(
        admin,
        false,
        &format!("mkdir {seq}\nput out {seq}/pending\nget {seq}/pending check\n"),
    )?;
    if fs::read(admin.join("check"))? != bytes {
        return Err("staged bytes changed".into());
    }
    sftp(
        admin,
        false,
        &format!("rename {seq}/pending {seq}/record\nget {seq}/record check\n"),
    )?;
    if fs::read(admin.join("check"))? != bytes {
        return Err("publication readback mismatch".into());
    }
    Ok(())
}

fn seal(admin: &Path, recipient: &str, record: &Record) -> Result<Vec<u8>> {
    let encrypted = run(
        tool("age")?.args(["-a", "-r", recipient]),
        &serde_json::to_vec(record)?,
    )?;
    let signature = run(
        tool("ssh-keygen")?
            .current_dir(admin)
            .args(["-Y", "sign", "-n", NS, "-f", "signer", "-"]),
        &encrypted,
    )?;
    Ok(serde_json::to_vec(&Envelope {
        ciphertext: String::from_utf8(encrypted)?,
        signature: String::from_utf8(signature)?,
    })?)
}

fn open(host: &Path, bytes: &[u8]) -> Result<Record> {
    if bytes.len() > LIMIT {
        return Err("oversized download".into());
    }
    let envelope: Envelope = serde_json::from_slice(bytes)?;
    fs::write(host.join("signature"), envelope.signature)?;
    run(
        tool("ssh-keygen")?.current_dir(host).args([
            "-Y",
            "verify",
            "-f",
            "allowed",
            "-I",
            "administrator",
            "-n",
            NS,
            "-s",
            "signature",
        ]),
        envelope.ciphertext.as_bytes(),
    )?;
    let plaintext = run(
        tool("age")?
            .current_dir(host)
            .args(["-d", "-i", "identity"]),
        envelope.ciphertext.as_bytes(),
    )?;
    Ok(serde_json::from_slice(&plaintext)?)
}

struct Trust<'a> {
    plan: &'a Host,
    installation: String,
    // One deployment stream in the synthetic installation.
    deployment: &'a str,
}

fn validate(host: &Path, trust: &Trust, bytes: &[u8]) -> Result<Record> {
    let record = open(host, bytes)?;
    let expected = trust
        .plan
        .guests
        .get(&record.deployment)
        .ok_or("unknown assignment")?;
    if record.schema != 1
        || trust.plan.schema != 1
        || trust.plan.system != "incus"
        || record.project != "test"
        || record.project != trust.plan.project
        || record.deployment != trust.deployment
        || record.host != trust.plan.id
        || record.installation != trust.installation
        || record.service != expected.service
        || record.protected != expected.protected
        || [
            &record.operation,
            &record.repository,
            &record.writer,
            &record.escrow,
        ]
        .iter()
        .any(|s| s.is_empty())
        || record.credential.as_deref() == Some("")
    {
        return Err("scope mismatch".into());
    }
    Ok(record)
}

fn save(host: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(host)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(host.join(name))?;
    File::open(host)?.sync_all()?;
    Ok(())
}

// Fetch only from the configured SFTP directory. Intermediate grants are
// verified in memory and cannot become active while catching up.
fn reconcile(host: &Path, trust: &Trust, signed: &[u8], now: u64) -> Result<bool> {
    let head = index::observe(host, trust, signed, now)?;
    let old = fs::read(host.join("active"))?;
    let (bytes, record) = catch_up(host, trust, &head, &old, "")?;
    if bytes != old {
        save(host, "active", &bytes)?;
    }
    Ok(record.credential.is_some())
}

fn catch_up(
    host: &Path,
    trust: &Trust,
    head: &index::Head,
    old: &[u8],
    prefix: &str,
) -> Result<(Vec<u8>, Record)> {
    let mut bytes = old.to_vec();
    let mut prior = if bytes == b"unassigned" {
        None
    } else {
        Some(validate(host, trust, &bytes)?)
    };
    let start = prior.as_ref().map_or(0, |r| r.sequence);
    if head.sequence < start || head.sequence - start > 64 {
        return Err("rollback or catch-up limit exceeded".into());
    }
    while prior.as_ref().map_or(0, |r| r.sequence) < head.sequence {
        let seq = prior.as_ref().map_or(1, |r| r.sequence + 1);
        sftp(host, true, &format!("get {prefix}{seq}/record received\n"))?;
        let next = fs::read(host.join("received"))?;
        let current = validate(host, trust, &next)?;
        if current.sequence != seq
            || match &prior {
                None => !current.previous.is_empty(),
                Some(old) => {
                    current.previous != digest(&bytes) || current.repository != old.repository
                }
            }
        {
            return Err("gap or changed stream binding".into());
        }
        bytes = next;
        prior = Some(current);
    }
    if digest(&bytes) != head.digest {
        return Err("index and storage disagree".into());
    }
    let record = prior.ok_or("missing grant")?;
    Ok((bytes, record))
}

fn identity(dir: &Path) -> Result<String> {
    run(
        tool("age-keygen")?
            .current_dir(dir)
            .args(["-o", "identity"]),
        b"",
    )?;
    Ok(String::from_utf8(run(
        tool("age-keygen")?
            .current_dir(dir)
            .args(["-y", "identity"]),
        b"",
    )?)?
    .trim()
    .to_string())
}

pub(super) fn lifecycle_test() -> Result<()> {
    agent::executor::fingerprint()?;
    let hosts = serde_json::from_str(
        r#"{"vm":{"id":"vm","schema":1,"system":"incus","project":"test","guests":{"reference":{"service":"reference-container","protected":["persist"]}}}}"#,
    )?;
    demo(&hosts, true)
}

pub(super) fn demo(hosts: &Map<Host>, live: bool) -> Result<()> {
    let deployment = if live { "reference" } else { "archive" };
    println!("Local SFTP rehearsal with disposable keys and synthetic data.");
    let root = tempfile::tempdir()?;
    let admin = root.path().join("admin");
    let host = root.path().join("host");
    let other = root.path().join("other");
    for dir in [&admin, &host, &other, &root.path().join("box")] {
        fs::create_dir(dir)?;
    }
    run(
        tool("ssh-keygen")?
            .current_dir(&admin)
            .args(["-q", "-t", "ed25519", "-N", "", "-f", "signer"]),
        b"",
    )?;
    let signer = fs::read_to_string(admin.join("signer.pub"))?;
    for dir in [&host, &other] {
        fs::write(dir.join("allowed"), format!("administrator {signer}"))?;
    }
    let recipient = identity(&host)?;
    identity(&other)?;
    let plan = hosts.get("vm").ok_or("missing VM fixture")?;
    let guest = plan.guests.get(deployment).ok_or("missing guest fixture")?;
    let mut record = Record {
        schema: 1,
        project: plan.project.clone(),
        host: plan.id.clone(),
        installation: digest(recipient.as_bytes()),
        sequence: 1,
        previous: String::new(),
        deployment: deployment.into(),
        service: guest.service.clone(),
        protected: guest.protected.clone(),
        repository: "synthetic-repo".into(),
        operation: "reservation-1".into(),
        escrow: "verified-fixture".into(),
        writer: "writer-1".into(),
        credential: Some("synthetic-writer-material".into()),
    };
    let first = seal(&admin, &recipient, &record)?;
    let trust = Trust {
        plan,
        installation: record.installation.clone(),
        deployment,
    };
    // Simulate an independent publisher and an authenticated pairing response.
    let publisher = root.path().join("publisher");
    fs::create_dir(&publisher)?;
    run(
        tool("ssh-keygen")?
            .current_dir(&publisher)
            .args(["-q", "-t", "ed25519", "-N", "", "-f", "signer"]),
        b"",
    )?;
    let index_key = fs::read_to_string(publisher.join("signer.pub"))?;
    fs::write(host.join("index-allowed"), format!("index {index_key}"))?;
    let now = 1_800_000_000; // Deterministic fixture clock.
    let mut snapshot = index::Index {
        schema: 1,
        project: plan.project.clone(),
        host: plan.id.clone(),
        installation: record.installation.clone(),
        generation: 1,
        issued: now,
        expires: now + 3600,
        heads: vec![],
    };
    let initial = index::sign(&publisher, &snapshot)?;
    save(
        &host,
        "seen",
        format!("bootstrap:{}", digest(&initial)).as_bytes(),
    )?;
    save(&host, "active", b"unassigned")?;
    // An empty signed pairing index establishes the floor without assigning a guest.
    if index::observe(&host, &trust, &initial, now).is_ok()
        || fs::read(host.join("seen"))? != initial
    {
        return Err("empty pairing index failed".into());
    }
    publish(&admin, 1, &first)?;
    snapshot.generation += 1;
    snapshot.heads.push(index::Head {
        deployment: deployment.into(),
        sequence: 1,
        digest: digest(&first),
    });
    index::rehearse_publisher(&host, &admin, &publisher, &trust, &snapshot)?;
    if live {
        return Ok(());
    }
    let grant = index::sign(&publisher, &snapshot)?;
    if reconcile(&host, &trust, &index::sign(&admin, &snapshot)?, now).is_ok()
        || reconcile(&host, &trust, &grant, now - 1).is_ok()
        || reconcile(&host, &trust, &grant, now + 3600).is_ok()
    {
        return Err("wrong signer or invalid time accepted".into());
    }
    let mut wrong = snapshot.clone();
    wrong.installation = "different".into();
    if reconcile(&host, &trust, &index::sign(&publisher, &wrong)?, now).is_ok() {
        return Err("wrong installation accepted".into());
    }
    if !reconcile(&host, &trust, &grant, now)? || !reconcile(&host, &trust, &grant, now)? {
        return Err("expected assignment".into());
    }
    println!(
        "Independent index verified. Wrong signer, wrong installation and invalid times rejected."
    );
    let received = fs::read(host.join("received"))?;
    if sftp(&host, true, "put received blocked\n").is_ok()
        || sftp(&host, true, "rm 1/record\n").is_ok()
        || publish(&admin, 1, &first).is_ok()
        || open(&other, &received).is_ok()
    {
        return Err("unexpected access or duplicate publication".into());
    }
    let mut changed: Envelope = serde_json::from_slice(&received)?;
    changed.ciphertext.push(' ');
    if open(&host, &serde_json::to_vec(&changed)?).is_ok()
        || reconcile(&host, &trust, &initial, now).is_ok()
    {
        return Err("accepted tampering or replay".into());
    }
    println!("Read-only SFTP, recipient isolation and signature checks passed.");
    record.previous = digest(&first);
    record.sequence = 2;
    record.project = "prod".into();
    if validate(&host, &trust, &seal(&admin, &recipient, &record)?).is_ok() {
        return Err("accepted cross-project grant".into());
    }
    record.project = "test".into();
    record.credential = None;
    record.operation = "withdrawal-2".into();
    let withdrawal = seal(&admin, &recipient, &record)?;
    publish(&admin, 2, &withdrawal)?;
    snapshot.generation += 1;
    snapshot.heads[0].sequence = 2;
    snapshot.heads[0].digest = digest(&withdrawal);
    let revoked = index::sign(&publisher, &snapshot)?;
    // Simulate storage lag after publication. Never fall back to the old grant.
    let slot = root.path().join("box/2/record");
    fs::rename(&slot, slot.with_extension("offline"))?;
    if reconcile(&host, &trust, &revoked, now).is_ok()
        || reconcile(&host, &trust, &grant, now).is_ok()
        || fs::read(host.join("active"))? != first
    {
        return Err("unsafe fallback during storage outage".into());
    }
    fs::rename(slot.with_extension("offline"), &slot)?;
    if reconcile(&host, &trust, &revoked, now)? {
        return Err("withdrawal failed".into());
    }
    println!("Withheld withdrawal blocked old authority. Retry applied the withdrawal.");
    // A second simulated run starts from the enrolled state, having missed both publications.
    save(&host, "seen", &initial)?;
    save(&host, "active", b"unassigned")?;
    let mut bad = snapshot.clone();
    bad.heads[0].digest = digest(b"wrong");
    if reconcile(&host, &trust, &index::sign(&publisher, &bad)?, now).is_ok()
        || fs::read(host.join("active"))? != b"unassigned"
        || reconcile(&host, &trust, &revoked, now).is_ok()
    {
        return Err("accepted a digest mismatch or conflicting index".into());
    }
    save(&host, "seen", &initial)?;
    for field in ["sequence", "previous"] {
        let mut invalid = open(&host, &withdrawal)?;
        if field == "sequence" {
            invalid.sequence = 3;
        } else {
            invalid.previous = digest(b"wrong");
        }
        fs::write(&slot, seal(&admin, &recipient, &invalid)?)?;
        if reconcile(&host, &trust, &revoked, now).is_ok()
            || fs::read(host.join("active"))? != b"unassigned"
        {
            return Err("accepted a broken chain".into());
        }
    }
    fs::write(&slot, &withdrawal)?;
    if reconcile(&host, &trust, &revoked, now)? || fs::read(host.join("active"))? != withdrawal {
        return Err("offline host did not converge on withdrawal".into());
    }
    fs::rename(host.join("seen"), host.join("saved-checkpoint"))?;
    if reconcile(&host, &trust, &grant, now).is_ok() {
        return Err("accepted missing checkpoint".into());
    }
    root.close()?;
    println!("Offline catch-up skipped the superseded grant. Conflicts, gaps and missing checkpoint rejected. Fixture removed.");
    Ok(())
}
