//! Renew a pinned, administrator-signed test fleet. No network or grant credentials.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const APPROVAL: &str = "incus-lab-provisioning-approval-v1";
const INDEX: &str = "incus-lab-provisioning-index-v1";
const LIMIT: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    schema: u32,
    project: String,
    valid_until: u64,
    hosts: Vec<Host>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    host: String,
    installation: String,
    heads: Vec<Head>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    deployment: String,
    sequence: u64,
    digest: String,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    schema: u32,
    project: &'a str,
    generation: u64,
    issued: u64,
    expires: u64,
    #[serde(flatten)]
    scope: &'a Host,
}

#[derive(Serialize)]
struct Signed {
    body: String,
    signature: String,
}

fn id(s: &str) -> bool {
    s.len() <= 63
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn validate(approval: &Approval, generation: u64, now: u64) -> Result<()> {
    if approval.schema != 1
        || approval.project != "test"
        || approval.hosts.is_empty()
        || approval.valid_until <= now
        || generation == 0
    {
        return Err("invalid or expired test fleet approval".into());
    }
    let mut names = BTreeSet::new();
    let mut installations = BTreeSet::new();
    for h in &approval.hosts {
        if !id(&h.host)
            || !names.insert(&h.host)
            || !digest(&h.installation)
            || !installations.insert(&h.installation)
        {
            return Err("invalid or duplicate host identity".into());
        }
        let mut streams = BTreeSet::new();
        for head in &h.heads {
            if !id(&head.deployment)
                || !streams.insert(&head.deployment)
                || head.sequence == 0
                || !digest(&head.digest)
            {
                return Err("invalid or duplicate stream".into());
            }
        }
    }
    Ok(())
}

fn keygen() -> Command {
    let mut cmd = Command::new(option_env!("SSH_KEYGEN").unwrap_or("ssh-keygen"));
    cmd.env_clear();
    cmd
}

fn execute(cmd: &mut Command, message: &[u8]) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().unwrap().write_all(message);
    let result = child.wait_with_output()?;
    written?;
    if !result.status.success() {
        return Err("OpenSSH signature check or signing failed".into());
    }
    Ok(result.stdout)
}

fn pin(var: &str) -> Result<String> {
    let value = std::env::var(var)?;
    let fields: Vec<_> = value.split_ascii_whitespace().collect();
    if fields.len() < 2
        || fields[0] != "ssh-ed25519"
        || !fields[1]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
    {
        return Err("expected an Ed25519 public key".into());
    }
    Ok(format!("ssh-ed25519 {}", fields[1]))
}

fn verify(dir: &Path, public: &str, ns: &str, message: &[u8], signature: &[u8]) -> Result<()> {
    let allowed = dir.join("allowed");
    let sig = dir.join("sig");
    fs::write(&allowed, format!("publisher {public}\n"))?;
    fs::write(&sig, signature)?;
    execute(
        keygen()
            .args(["-Y", "verify", "-I", "publisher", "-n", ns, "-f"])
            .arg(allowed)
            .arg("-s")
            .arg(sig),
        message,
    )?;
    Ok(())
}

fn main() -> Result<()> {
    let generation = std::env::var("GITHUB_RUN_NUMBER")?.parse::<u64>()?;
    let admin = pin("APPROVAL_PUBLIC_KEY")?;
    let publisher = pin("INDEX_PUBLIC_KEY")?;
    if admin == publisher {
        return Err("approval and renewal require separate keys".into());
    }
    let root = Path::new("provisioning/approved");
    let raw = fs::read(root.join("fleet.json"))?;
    let signature = fs::read(root.join("fleet.json.sig"))?;
    if raw.len() > LIMIT
        || signature.len() > 4096
        || format!("{:x}", Sha256::digest(&raw)) != std::env::var("APPROVAL_SHA256")?
    {
        return Err("approval too large or digest not pinned".into());
    }
    let tmp = tempfile::tempdir()?;
    verify(tmp.path(), &admin, APPROVAL, &raw, &signature)?;
    let approved: Approval = serde_json::from_slice(&raw)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    validate(&approved, generation, now)?;
    let mut key = tempfile::NamedTempFile::new_in(tmp.path())?;
    let len = std::io::copy(&mut std::io::stdin().lock().take(8193), &mut key)?;
    if len == 0 || len > 8192 {
        return Err("missing or oversized renewal key".into());
    }
    key.flush()?;
    let stage = tempfile::tempdir_in(".")?;
    // Carry the exact reviewed bytes so a host can independently check the offline approval.
    let proof = Signed {
        body: String::from_utf8(raw)?,
        signature: String::from_utf8(signature)?,
    };
    File::create_new(stage.path().join("_approval.json"))?
        .write_all(&serde_json::to_vec(&proof)?)?;
    for h in &approved.hosts {
        let body = serde_json::to_string(&Snapshot {
            schema: 1,
            project: &approved.project,
            generation,
            issued: now,
            expires: approved.valid_until.min(now + 3600),
            scope: h,
        })?;
        let sig = execute(
            keygen()
                .args(["-Y", "sign", "-n", INDEX, "-f"])
                .arg(key.path())
                .arg("-"),
            body.as_bytes(),
        )?;
        verify(tmp.path(), &publisher, INDEX, body.as_bytes(), &sig)?;
        let signed = serde_json::to_vec(&Signed {
            body,
            signature: String::from_utf8(sig)?,
        })?;
        if signed.len() > LIMIT {
            return Err("signed index exceeds receiver limit".into());
        }
        File::create_new(stage.path().join(format!("{}.json", h.host)))?.write_all(&signed)?;
    }
    if Path::new("published").try_exists()? {
        return Err("output already exists".into());
    }
    fs::rename(stage.path(), "published")?;
    println!(
        "Published {} test indexes for generation {generation}",
        approved.hosts.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Approval {
        Approval {
            schema: 1,
            project: "test".into(),
            valid_until: 100,
            hosts: vec![Host {
                host: "vm".into(),
                installation: "a".repeat(64),
                heads: vec![Head {
                    deployment: "archive".into(),
                    sequence: 1,
                    digest: "b".repeat(64),
                }],
            }],
        }
    }
    #[test]
    fn scope_and_expiry() {
        let mut a = fixture();
        assert!(validate(&a, 1, 99).is_ok());
        assert!(validate(&a, 1, 100).is_err());
        assert!(validate(&a, 0, 99).is_err());
        a.project = "prod".into();
        assert!(validate(&a, 1, 99).is_err());
    }
    #[test]
    fn reject_ambiguous_streams_and_paths() {
        let mut a = fixture();
        a.hosts[0]
            .heads
            .push(fixture().hosts.remove(0).heads.remove(0));
        assert!(validate(&a, 1, 99).is_err());
        let mut a = fixture();
        a.hosts[0].host = "../host".into();
        assert!(validate(&a, 1, 99).is_err());
        let mut a = fixture();
        a.hosts.push(fixture().hosts.remove(0));
        assert!(validate(&a, 1, 99).is_err());
    }
}
