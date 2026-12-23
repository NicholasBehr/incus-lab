//! Workstation fleet inventory and append-only signed placement snapshots.
//! A snapshot is portable. It contains public profiles and sibling filenames,
//! never a workstation directory, agent socket, or service recovery material.
use super::*;
use onboarding::{get_document, public_profile, save_new, store_document, validate_profile};
use std::os::unix::fs::OpenOptionsExt;

const PURPOSE: &str = "fleet-placement-v1";
const PREFIX: &str = "incus-fleet-";
type Profiles = BTreeMap<String, Value>;

pub fn check_machine(cfg: &Value, id: &str) -> Result<()> {
    hexid(id, 32)?;
    let response = tailscale_query(s(&cfg["hostAddress"])?, &[
        "id -un && hostname -s && test -x /run/current-system/sw/bin/backup-enroll-relay && cat /etc/machine-id && cat /etc/incus-platform.json"
    ])?;
    let mut fields = response.splitn(4, '\n');
    let expected = s(&cfg["trust"]["host"])?;
    require(fields.next()==Some("admin") && fields.next()==Some(expected) && fields.next()==Some(id),
        "Unexpected admin account, logical host, relay or machine ID. Inspect the destination independently.")?;
    let platform = decode(
        fields
            .next()
            .ok_or("Host needs the fleet gateway release")?,
    )?;
    require(
        platform["protocol"] == 1 && platform["host"] == expected,
        "Host management protocol or platform identity mismatch",
    )
}

fn directory(path: &Path) -> Result<&Path> {
    Ok(path.parent().ok_or("Missing fleet directory")?)
}

fn read(path: &Path) -> Result<Value> {
    require(
        path.symlink_metadata()?.is_file(),
        "Expected a regular inventory or profile file",
    )?;
    decode(fs::read(path)?)
}

fn validate(fleet: &Value, mut load: impl FnMut(&str) -> Result<Value>) -> Result<Profiles> {
    fields(fleet, "version hosts placements")?;
    let hosts = list(&fleet["hosts"])?;
    require(
        fleet["version"] == 1 && !hosts.is_empty(),
        "Expected version 1 fleet with at least one host",
    )?;
    let mut identities = BTreeSet::new();
    let mut paths = BTreeSet::from(["fleet.json".to_string()]);
    let mut machines = BTreeSet::new();
    let mut addresses = BTreeSet::new();
    let mut profiles = Profiles::new();
    for row in hosts {
        fields(row, "host aliases profile machineId")?;
        let host = name(s(&row["host"])?)?;
        for alias in std::iter::once(&row["host"]).chain(list(&row["aliases"])?) {
            require(
                identities.insert(name(s(alias)?)?.to_ascii_lowercase()),
                "Duplicate host name or alias",
            )?;
        }
        let id = hexid(s(&row["machineId"])?, 32)?;
        require(
            id != "00000000000000000000000000000000" && machines.insert(id),
            "Missing or duplicate machine ID",
        )?;
        let filename = s(&row["profile"])?;
        valid(r"[A-Za-z0-9_][A-Za-z0-9_.-]*\.json", filename)?;
        require(
            paths.insert(filename.to_ascii_lowercase()),
            "Each host needs its own sibling profile file",
        )?;
        let cfg = validate_profile(load(filename)?)?;
        require(
            cfg["trust"]["host"] == host,
            "Fleet host and logical profile host do not match",
        )?;
        let address = s(&cfg["hostAddress"])?
            .trim_end_matches('.')
            .to_ascii_lowercase();
        require(addresses.insert(address), "Duplicate Tailscale destination")?;
        profiles.insert(host.to_owned(), cfg);
    }
    for (service, host) in fleet["placements"]
        .as_object()
        .ok_or("Expected a service placement map")?
    {
        name(service)?;
        require(
            profiles.contains_key(s(host)?),
            "Placement must reference a canonical fleet host",
        )?;
    }
    Ok(profiles)
}

pub fn fleet_profiles(file: &Path) -> Result<(Value, Profiles)> {
    let dir = directory(file)?;
    let fleet = read(file)?;
    let profiles = validate(&fleet, |path| read(&dir.join(path)))?;
    Ok((fleet, profiles))
}

fn contents(fleet: &Value, profiles: &Profiles, vault: &str, signer: &str) -> Result<Value> {
    let mut files = BTreeMap::new();
    for row in list(&fleet["hosts"])? {
        let cfg = profiles
            .get(s(&row["host"])?)
            .ok_or("Missing host profile")?;
        require(
            cfg["trust"]["vault"] == vault && cfg["trust"]["signer"] == signer,
            "Fleet escrow requires the same vault and receipt signer for every host",
        )?;
        files.insert(s(&row["profile"])?, decode(public_profile(cfg)?)?);
    }
    Ok(json!({"fleet":fleet,"profiles":files}))
}

fn unpack(snapshot: &Value, vault: &str, signer: &str) -> Result<()> {
    fields(snapshot, "fleet profiles")?;
    let fleet = &snapshot["fleet"];
    let profiles = validate(fleet, |path| Ok(snapshot["profiles"][path].clone()))?;
    require(
        contents(fleet, &profiles, vault, signer)? == *snapshot,
        "Unexpected files in signed fleet document",
    )
}

#[derive(Default)]
struct History {
    seq: usize,
    head: Option<String>,
    latest: Option<Value>,
}

impl History {
    fn advance(&mut self, doc: &Value, vault: &str, signer: &str) -> Result<()> {
        let body = verify(doc, PURPOSE, signer)?;
        fields(&body, "version vault sequence previous snapshot")?;
        require(
            body["version"] == 1
                && body["vault"] == vault
                && body["sequence"] == self.seq + 1
                && body["previous"] == json!(self.head),
            "Invalid placement history or missing previous document",
        )?;
        unpack(&body["snapshot"], vault, signer)?;
        self.seq += 1;
        self.head = Some(digest(encode(doc)));
        self.latest = Some(body["snapshot"].clone());
        Ok(())
    }
    fn append(&self, vault: &str, snapshot: &Value, key: &Path) -> Result<Value> {
        signed(
            PURPOSE,
            &json!({"version":1,"vault":vault,"sequence":self.seq+1,"previous":self.head,"snapshot":snapshot}),
            key,
        )
    }
}

fn history(vault: &str, signer: &str) -> Result<History> {
    let rows = items(vault)?;
    let mut order = BTreeMap::new();
    for item in list(&rows)? {
        let Some(rest) = s(&item["title"])?.strip_prefix(PREFIX) else {
            continue;
        };
        valid(r"[0-9]{8}\.json", rest)?;
        let seq = rest[..8].parse::<usize>()?;
        require(
            item["category"] == "DOCUMENT"
                && item["vault"]["id"] == vault
                && order.insert(seq, item_id(&item["id"])?).is_none(),
            "Ambiguous fleet history, inspect the vault",
        )?;
    }
    let mut chain = History::default();
    for (seq, id) in order {
        require(seq == chain.seq + 1, "Missing signed fleet history")?;
        chain.advance(&get_document(vault, id)?, vault, signer)?;
    }
    Ok(chain)
}

// Validate all files and collisions before writing any. Publish the inventory
// last. Identical files allow resumption after an interrupted clean import.
fn install(file: &Path, snapshot: &Value, vault: &str, signer: &str) -> Result<()> {
    unpack(snapshot, vault, signer)?;
    let dir = directory(file)?;
    let mut missing = vec![];
    let profiles = snapshot["profiles"]
        .as_object()
        .ok_or("Missing profile files")?;
    for (path, value) in profiles
        .iter()
        .map(|(name, cfg)| (dir.join(name), cfg))
        .chain(std::iter::once((file.to_owned(), &snapshot["fleet"])))
    {
        if path.try_exists()? {
            require(
                read(&path)? == *value,
                "Conflicting workstation file. Import into a clean directory.",
            )?;
        } else {
            missing.push((path, vault_json(value)?));
        }
    }
    for (path, bytes) in missing {
        save_new(&path, &bytes)?;
    }
    Ok(())
}

/// Bind the operation to the actual fleet loaded for routing. Rereading the
/// profile here could accidentally validate a different destination.
pub fn reviewed_snapshot(file: &Path, fleet: &Value, profiles: &Profiles) -> Result<String> {
    let mut plain = profiles.clone();
    for row in list(&fleet["hosts"])? {
        let cfg = plain
            .get_mut(s(&row["host"])?)
            .ok_or("Missing fleet profile")?;
        if let Some(id) = cfg
            .as_object_mut()
            .ok_or("Invalid profile")?
            .remove("machineId")
        {
            require(id == row["machineId"], "Changed fleet machine identity")?;
        }
    }
    let cfg = plain.values().next().ok_or("Missing fleet profiles")?;
    let vault = item_id(&cfg["trust"]["vault"])?;
    let signer = s(&cfg["signingKey"])?;
    let snapshot = contents(fleet, &plain, vault, signer)?;
    let expected = read(&directory(file)?.join(".fleet-head")).map_err(|_| {
        "Missing fleet checkpoint. Verify deploy hosts escrow or import a signed fleet."
    })?;
    let signed = history(vault, signer)?;
    require(signed.latest.as_ref() == Some(&snapshot) && expected == json!(signed.head),
        "Fleet differs from signed placement history. Reconcile deploy hosts escrow before continuing.")?;
    signed.head.ok_or_else(|| "Missing fleet digest".into())
}

fn escrow(file: &Path, checkpoint: &Path) -> Result<String> {
    let (fleet, profiles) = fleet_profiles(file)?;
    let cfg = profiles.values().next().ok_or("Missing profiles")?;
    let vault = item_id(&cfg["trust"]["vault"])?;
    let signer = s(&cfg["signingKey"])?;
    let snapshot = contents(&fleet, &profiles, vault, signer)?;
    let existing = history(vault, signer)?;
    let expected = if checkpoint.try_exists()? {
        read(checkpoint)?
    } else {
        Value::Null
    };
    require(
        expected==json!(existing.head),
        "Fleet history differs from this workstation. Verify the independent digest and reconcile before signing.",
    )?;
    if existing.latest.as_ref() == Some(&snapshot) {
        return existing
            .head
            .ok_or_else(|| "Missing placement digest".into());
    }
    let tmp = tempfile::tempdir()?;
    select_keys(cfg, tmp.path())?;
    println!(
        "Review the placements and machine identities in vault {vault}\n{}",
        serde_json::to_string_pretty(&fleet)?
    );
    approve("Sign and save a new fleet snapshot and all public profiles?")?;
    let doc = existing.append(vault, &snapshot, &tmp.path().join("signingKey.pub"))?;
    verify(&doc, PURPOSE, signer)?;
    let hash = digest(encode(&doc));
    let title = format!("{PREFIX}{:08}.json", existing.seq + 1);
    // Remember intent before a write with uncertain outcome. Never silently
    // recreate an earlier state if a vault document has been removed.
    save(checkpoint, &json!(hash))?;
    println!("Keep this fleet digest independently {hash}");
    store_document(vault, &title, &vault_json(&doc)?)?;
    Ok(hash)
}

pub fn fleet_command(args: &[&str], file: &Path) -> Result<()> {
    terminal()?;
    let dir = directory(file)?;
    private_dir(dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(".fleet-lock"))?;
    lock.try_lock()
        .map_err(|_| "Another fleet escrow or import is active")?;
    let checkpoint = dir.join(".fleet-head");
    match args {
        ["escrow"] => {
            let hash = escrow(file, &checkpoint)?;
            println!("Verified signed fleet history. Independent digest {hash}");
        }
        ["import", vault, key, expected] => {
            valid("[a-z0-9]{26}", vault)?;
            hexid(expected, 64)?;
            let signer = fs::read_to_string(key)?
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            public(&signer)?;
            let chain = history(vault, &signer)?;
            require(
                chain.head.as_deref() == Some(*expected),
                "Fleet digest mismatch. Nothing imported.",
            )?;
            require(
                !checkpoint.try_exists()? || read(&checkpoint)? == *expected,
                "Conflicting fleet checkpoint. Import on a clean workstation.",
            )?;
            let snapshot = chain.latest.ok_or("Missing signed inventory")?;
            println!(
                "Verified {} signed fleet snapshots.\n{}",
                chain.seq,
                serde_json::to_string_pretty(&snapshot["fleet"])?
            );
            approve("Import public profiles and fleet without overwriting local files?")?;
            install(file, &snapshot, vault, &signer)?;
            save(&checkpoint, &json!(expected))?;
            println!("Imported {}", file.display());
        }
        _ => {
            return Err(
                "Expected escrow or import VAULT_ID TRUSTED_SIGNER.pub INDEPENDENT_DIGEST".into(),
            )
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(signer: &str) -> Value {
        let key = |c: &str| format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", c.repeat(43));
        let profile = |host: &str| {
            json!({
                "trust":{"host":host,"storage":"test@box","vault":"v".repeat(26),
                         "pin22":key("b"),"pin23":key("c"),"signer":signer},
                "storageKey":key("d"),"maintenanceItem":"m".repeat(26),"hostAddress":host
            })
        };
        json!({"fleet":{"version":1,"hosts":[
            {"host":"incus-lab","aliases":["lab"],"profile":"profile.json","machineId":"1".repeat(32)},
            {"host":"incus-cloud","aliases":["cloud"],"profile":"cloud.json","machineId":"2".repeat(32)}
        ],"placements":{"photos":"incus-lab"}},"profiles":{
            "profile.json":profile("incus-lab"),"cloud.json":profile("incus-cloud")
        }})
    }

    #[test]
    fn reject_ambiguous_or_misdirected_fleets() -> Result<()> {
        let signer = format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", "a".repeat(43));
        let vault = "v".repeat(26);
        let snapshot = fixture(&signer);
        unpack(&snapshot, &vault, &signer)?;
        for (field, value) in [
            ("/fleet/version", json!(2)),
            ("/fleet/hosts/1/aliases/0", json!("incus-lab")),
            ("/fleet/hosts/1/aliases/0", json!("LAB")),
            ("/fleet/hosts/1/machineId", json!("1".repeat(32))),
            ("/fleet/hosts/1/profile", json!("../other.json")),
            ("/fleet/hosts/1/profile", json!("profile.json")),
            ("/fleet/placements/photos", json!("missing")),
            ("/profiles/cloud.json/hostAddress", json!("INCUS-LAB.")),
            ("/profiles/cloud.json/trust/host", json!("incus-lab")),
            ("/profiles/cloud.json/trust/vault", json!("z".repeat(26))),
        ] {
            let mut invalid = snapshot.clone();
            *invalid.pointer_mut(field).unwrap() = value;
            assert!(unpack(&invalid, &vault, &signer).is_err(), "{field}");
        }
        Ok(())
    }

    #[test]
    fn signed_history_and_clean_import() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = dir.path().join("signer");
        run(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
                .arg(&key),
            b"",
        )?;
        let signer = fs::read_to_string(key.with_extension("pub"))?;
        let signer = signer.trim();
        let vault = "v".repeat(26);
        let mut chain = History::default();
        let mut snapshot = fixture(signer);
        let first = chain.append(&vault, &snapshot, &key)?;
        chain.advance(&first, &vault, signer)?;
        snapshot["fleet"]["placements"]["photos"] = json!("incus-cloud");
        let second = chain.append(&vault, &snapshot, &key)?;
        assert!(History::default().advance(&second, &vault, signer).is_err());
        assert!(chain.advance(&first, &vault, signer).is_err());
        let mut tampered = second.clone();
        tampered["message"]["body"]["snapshot"]["fleet"]["placements"]["photos"] =
            json!("incus-lab");
        assert!(chain.advance(&tampered, &vault, signer).is_err());
        chain.advance(&decode(vault_json(&second)?)?, &vault, signer)?;
        assert_eq!(chain.head, Some(digest(encode(&second))));
        let root = tempfile::tempdir()?;
        let path = root.path().join("fleet.json");
        let latest = chain.latest.unwrap();
        install(&path, &latest, &vault, signer)?;
        install(&path, &latest, &vault, signer)?;
        let (fleet, profiles) = fleet_profiles(&path)?;
        assert_eq!(contents(&fleet, &profiles, &vault, signer)?, snapshot);
        assert!(fs::read_to_string(&path)?.starts_with("{\n  "));
        let wrong = root.path().join("profile.json");
        fs::write(&wrong, b"{}")?;
        assert!(install(&path, &latest, &vault, signer).is_err());
        assert_eq!(fs::read(&wrong)?, b"{}");
        Ok(())
    }
}
