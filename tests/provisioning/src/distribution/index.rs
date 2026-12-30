//! Independent publication channel. Only the local rehearsal uses files for transport.
use super::*;

const NAMESPACE: &str = "incus-lab-provisioning-index-v1";
const MAX_LIFETIME: u64 = 3600;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Head {
    pub deployment: String,
    pub sequence: u64,
    pub digest: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Index {
    pub schema: u32,
    pub project: String,
    pub host: String,
    pub installation: String,
    pub generation: u64,
    pub issued: u64,
    pub expires: u64,
    pub heads: Vec<Head>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    body: String,
    signature: String,
}

pub(super) fn sign(dir: &Path, index: &Index) -> Result<Vec<u8>> {
    let body = serde_json::to_string(index)?;
    let signature = run(
        tool("ssh-keygen")?
            .current_dir(dir)
            .args(["-Y", "sign", "-n", NAMESPACE, "-f", "signer", "-"]),
        body.as_bytes(),
    )?;
    Ok(serde_json::to_vec(&Signed {
        body,
        signature: String::from_utf8(signature)?,
    })?)
}

pub(super) fn verify(host: &Path, trust: &Trust, raw: &[u8]) -> Result<Index> {
    if raw.len() > LIMIT {
        return Err("oversized index".into());
    }
    let signed: Signed = serde_json::from_slice(raw)?;
    let mut signature = tempfile::NamedTempFile::new_in(host)?;
    signature.write_all(signed.signature.as_bytes())?;
    run(
        tool("ssh-keygen")?
            .current_dir(host)
            .args([
                "-Y",
                "verify",
                "-f",
                "index-allowed",
                "-I",
                "index",
                "-n",
                NAMESPACE,
                "-s",
            ])
            .arg(signature.path()),
        signed.body.as_bytes(),
    )?;
    let index: Index = serde_json::from_str(&signed.body)?;
    if index.schema != 1
        || index.project != "test"
        || index.project != trust.plan.project
        || index.host != trust.plan.id
        || index.installation != trust.installation
        || index.generation == 0
        || index.expires <= index.issued
        || index.expires - index.issued > MAX_LIFETIME
    {
        return Err("invalid index scope or validity period".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for head in &index.heads {
        if !seen.insert(&head.deployment)
            || head.sequence == 0
            || head.digest.len() != 64
            || !head
                .digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("duplicate or invalid stream head".into());
        }
    }
    Ok(index)
}

impl Index {
    fn head(&self, id: &str) -> Result<&Head> {
        self.heads
            .iter()
            .find(|h| h.deployment == id)
            .ok_or_else(|| "missing stream head".into())
    }

    fn follows(&self, prior: &Self) -> Result<()> {
        if self.generation <= prior.generation || self.issued < prior.issued {
            return Err("index rollback or conflicting generation".into());
        }
        // Keep withdrawn streams as explicit tombstones, even on renewal.
        for old in &prior.heads {
            let new = self.head(&old.deployment)?;
            if new.sequence < old.sequence
                || (new.sequence == old.sequence && new.digest != old.digest)
            {
                return Err("stream rollback or conflicting digest".into());
            }
        }
        Ok(())
    }
}

// Single serialized consumer in the fixture. A retry may reuse identical bytes.
// Save the newest verified index even when storage has not caught up yet.
pub(super) fn observe(host: &Path, trust: &Trust, raw: &[u8], now: u64) -> Result<Head> {
    Ok(checkpoint(host, trust, raw, now)?
        .head(trust.deployment)?
        .clone())
}

pub(super) fn checkpoint(host: &Path, trust: &Trust, raw: &[u8], now: u64) -> Result<Index> {
    let index = verify(host, trust, raw)?;
    if now < index.issued || now >= index.expires {
        return Err("index outside validity period".into());
    }
    let path = host.join("seen");
    let prior = fs::read(&path)?;
    if prior != raw {
        if let Some(anchor) = prior.strip_prefix(b"bootstrap:") {
            if digest(raw).as_bytes() != anchor {
                return Err("wrong initial index".into());
            }
        } else {
            index.follows(&verify(host, trust, &prior)?)?;
        }
        save(host, "seen", raw)?;
    }
    Ok(index)
}

// Run the same binary as Actions with a disposable offline approval and renewal key.
pub(super) fn rehearse_publisher(
    host: &Path,
    admin: &Path,
    publisher: &Path,
    trust: &Trust,
    snapshot: &Index,
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inputs = dir.path().join("provisioning/approved");
    fs::create_dir_all(&inputs)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let fleet = serde_json::to_vec(&serde_json::json!({
        "schema":1, "project":"test", "valid_until":now+1800,
        "hosts":[{"host":snapshot.host,"installation":snapshot.installation,"heads":snapshot.heads}]
    }))?;
    let approver = dir.path().join("approver");
    fs::create_dir(&approver)?;
    run(
        tool("ssh-keygen")?
            .current_dir(&approver)
            .args(["-q", "-t", "ed25519", "-N", "", "-f", "signer"]),
        b"",
    )?;
    let signature = run(
        tool("ssh-keygen")?.current_dir(&approver).args([
            "-Y",
            "sign",
            "-n",
            "incus-lab-provisioning-approval-v1",
            "-f",
            "signer",
            "-",
        ]),
        &fleet,
    )?;
    fs::write(inputs.join("fleet.json.sig"), signature)?;
    let mut cmd = Command::new(option_env!("INDEX_PUBLISHER").ok_or("missing publisher")?);
    cmd.current_dir(dir.path())
        .env(
            "APPROVAL_PUBLIC_KEY",
            fs::read_to_string(approver.join("signer.pub"))?,
        )
        .env(
            "INDEX_PUBLIC_KEY",
            fs::read_to_string(publisher.join("signer.pub"))?,
        )
        .env("GITHUB_RUN_NUMBER", "42");
    let key = fs::read(publisher.join("signer"))?;
    let mut tampered = fleet.clone();
    tampered.push(b' ');
    fs::write(inputs.join("fleet.json"), &tampered)?;
    cmd.env("APPROVAL_SHA256", digest(&tampered));
    let output = dir.path().join("published");
    if run(&mut cmd, &key).is_ok() || output.exists() {
        return Err("changed signed approval accepted".into());
    }
    fs::write(inputs.join("fleet.json"), &fleet)?;
    if run(&mut cmd, &key).is_ok() || output.exists() {
        return Err("unpinned approval accepted".into());
    }
    cmd.env("APPROVAL_SHA256", digest(&fleet));
    if run(&mut cmd, &fs::read(admin.join("signer"))?).is_ok() || output.exists() {
        return Err("wrong publisher key accepted".into());
    }
    run(&mut cmd, &key)?;
    let raw = fs::read(output.join("vm.json"))?;
    let renewed = verify(host, trust, &raw)?;
    if renewed.generation != 42
        || renewed.issued < now
        || renewed.expires != now + 1800
        || serde_json::to_vec(&renewed.heads)? != serde_json::to_vec(&snapshot.heads)?
    {
        return Err("publisher changed the approved scope or expiry".into());
    }
    super::agent::rehearse(host, trust, &output, &approver, publisher, admin)?;
    println!(
        "Actions publisher verified end to end. Invalid approval, digest and signing key rejected."
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn baseline() -> Index {
        Index {
            schema: 1,
            project: "test".into(),
            host: "vm".into(),
            installation: "k".into(),
            generation: 1,
            issued: 1,
            expires: 5,
            heads: vec![Head {
                deployment: "archive".into(),
                sequence: 5,
                digest: digest(b"first"),
            }],
        }
    }

    #[test]
    fn monotonic_streams_survive_renewal() {
        let old = baseline();
        let mut next = old.clone();
        assert!(next.follows(&old).is_err());
        next.generation += 1;
        next.issued += 1;
        next.expires += 1;
        assert!(next.follows(&old).is_ok());
        next.heads[0].digest = digest(b"other");
        assert!(next.follows(&old).is_err());
        next.heads[0].sequence += 1;
        assert!(next.follows(&old).is_ok());
        next.heads[0].sequence = 4;
        assert!(next.follows(&old).is_err());
        next.heads.clear();
        assert!(next.follows(&old).is_err());
    }
}
