use super::*;
use std::{
    io::IsTerminal,
    os::unix::fs::{FileTypeExt, MetadataExt},
};

pub(super) fn document_title(cfg: &Value) -> Result<String> {
    Ok(format!(
        "backup-admin-profile-{}.json",
        name(s(&cfg["trust"]["host"])?)?
    ))
}
const ADDRESS: &str = "[A-Za-z0-9][A-Za-z0-9.-]*";

pub fn terminal() -> Result<()> {
    check_terminal(false)
}

fn check_terminal(report: bool) -> Result<()> {
    require(
        io::stdin().is_terminal()
            && (io::stdout().is_terminal() || (report && io::stderr().is_terminal())),
        "private interactive terminal required",
    )?;
    require(
        !["OP_SERVICE_ACCOUNT_TOKEN", "OP_CONNECT_TOKEN"]
            .iter()
            .any(|k| env::var_os(k).is_some_and(|v| !v.is_empty())),
        "use an interactive 1Password desktop session",
    )
}

fn lists_keys(list: &str, keys: [&str; 2]) -> bool {
    keys.iter().all(|key| {
        list.lines()
            .any(|line| line.split_whitespace().take(2).eq(key.split_whitespace()))
    })
}

// During single-threaded setup only. Never retry a refused signature on
// another agent. Public identity discovery precedes both possession proofs.
fn choose_agent(keys: [&str; 2]) -> Result<()> {
    let offers = |socket: &Path| {
        capture(
            Command::new("ssh-add")
                .arg("-L")
                .env("SSH_AUTH_SOCK", socket),
            b"",
            1024 * 1024,
            10,
        )
        .is_ok_and(|(status, out, _)| {
            status == 0 && lists_keys(&String::from_utf8_lossy(&out), keys)
        })
    };
    let current = env::var_os("SSH_AUTH_SOCK").filter(|v| !v.is_empty());
    if current.as_deref().is_some_and(|v| offers(Path::new(v))) {
        return Ok(());
    }
    for relative in [
        "Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock",
        ".1password/agent.sock",
    ] {
        let candidate = home()?.join(relative);
        if current.as_deref() == Some(candidate.as_os_str()) {
            continue;
        }
        if candidate
            .metadata()
            .is_ok_and(|m| m.file_type().is_socket() && m.uid() == unsafe { libc::geteuid() })
            && offers(&candidate)
        {
            env::set_var("SSH_AUTH_SOCK", candidate);
            eprintln!("SSH agent   Selected 1Password for both profile keys");
            return Ok(());
        }
    }
    // Explicit agents can support signing without listing public keys.
    require(
        current.is_some(),
        "No SSH agent offered both profile keys. Unlock 1Password, enable the vault in its SSH agent or set SSH_AUTH_SOCK. Verify with backup check-profile.",
    )
}

#[cfg(test)]
#[test]
fn agent_requires_both_exact_identities() {
    let keys = ["ssh-ed25519 one", "ssh-ed25519 two"];
    assert!(lists_keys(
        "ssh-ed25519 two signer\nssh-ed25519 one storage",
        keys
    ));
    assert!(!lists_keys("ssh-ed25519 one\nssh-ed25519 twoX", keys));
}

pub fn profile(path: &Path) -> Result<Value> {
    require(
        path.is_file(),
        "Profile missing. Supply the reviewed profile path or run backup init on your workstation.",
    )?;
    let mut cfg = decode(fs::read(path)?)?;
    fields(&cfg, "trust hostAddress storageKey maintenanceItem")?;
    let t = &cfg["trust"];
    validate_trust(t)?;
    item_id(&cfg["maintenanceItem"])?;
    valid(ADDRESS, s(&cfg["hostAddress"])?)?;
    require(
        public(s(&cfg["storageKey"])?)? != s(&t["signer"])?,
        "wrong or reused administrative identities",
    )?;
    cfg["signingKey"] = t["signer"].clone();
    Ok(cfg)
}

fn public_field(vault: &str, item: &str) -> Result<String> {
    let value = text(run(
        Command::new("op").args(["read", &format!("op://{vault}/{item}/public key")]),
        b"",
    )?)?;
    require(value.trim().lines().count() == 1, "invalid SSH public key")?;
    let key = value
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    public(&key)?;
    Ok(key)
}

pub fn select_keys(cfg: &Value, work: &Path) -> Result<()> {
    check_keys(cfg, work, false)
}

pub(crate) fn inventory_keys(cfg: &Value, work: &Path) -> Result<()> {
    check_keys(cfg, work, true)
}

fn check_keys(cfg: &Value, work: &Path, report: bool) -> Result<()> {
    check_terminal(report)?;
    let t = &cfg["trust"];
    let stored=public_field(s(&t["vault"])?,s(&cfg["maintenanceItem"])?).map_err(|_|"Cannot read the pinned 1Password SSH item's public key. Check the vault, item and desktop approval.")?;
    require(stored==cfg["storageKey"],"Storage key mismatch between 1Password and the trusted profile. Stop and check the key rotation.")?;
    eprintln!(
        "Storage     {}  (1Password public key matches profile)",
        t["storage"].as_str().unwrap_or("administrator")
    );
    choose_agent([s(&cfg["storageKey"])?, s(&cfg["signingKey"])?])?;
    for (key, label) in [
        ("storageKey", "storage administrator"),
        ("signingKey", "receipt signer"),
    ] {
        let path = work.join(format!("{key}.pub"));
        fs::write(&path, format!("{}\n", public(s(&cfg[key])?)?))?;
        let (status, _, _) = capture(
            Command::new("ssh-add").arg("-T").arg(path),
            b"", 1024, 120,
        ).map_err(|_| format!("Could not complete the {label} signature check. Verify OpenSSH is available and approve the request in 1Password."))?;
        require(status != 2, "Cannot reach the selected SSH agent. Check SSH_AUTH_SOCK and unlock 1Password, then run backup check-profile.")?;
        require(status == 0, &format!("SSH agent could not sign with the {label} key. Check the selected vault and approve the request in 1Password. No other agent was tried after signing failed."))?;
    }
    eprintln!("SSH agent   Storage administrator and receipt signer verified");
    Ok(())
}

fn choose(label: &str, rows: &[&Value], field: &str) -> Result<String> {
    require(
        !rows.is_empty(),
        &format!("No matching {label} entries. Check the selected account and vault."),
    )?;
    println!("{label}");
    for (i, row) in rows.iter().enumerate() {
        let title: String = s(&row[field])?
            .chars()
            .take(64)
            .map(|c| {
                if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
                    '?'
                } else {
                    c
                }
            })
            .collect();
        let extra = if field == "id" {
            ""
        } else {
            item_id(&row["id"])?
        };
        println!("  {:2}  {title}  {extra}", i + 1);
    }
    loop {
        let answer = prompt("Select a number or Enter to cancel > ")?;
        require(!answer.is_empty(), "Cancelled.")?;
        if let Some(i) = row_number(&answer, rows.len()) {
            return Ok(s(&rows[i]["id"])?.to_owned());
        }
        println!("Choose a listed number.");
    }
}

fn fingerprint(key: &str) -> Result<String> {
    let value = text(run(
        Command::new("ssh-keygen").args(["-E", "sha256", "-lf", "-"]),
        format!("{key}\n").as_bytes(),
    )?)?;
    Ok(value
        .split_whitespace()
        .nth(1)
        .ok_or("missing SSH fingerprint")?
        .to_owned())
}
fn provider_pin(host: &str, port: u16) -> Result<String> {
    let kind = if port == 22 { "rsa" } else { "ed25519" };
    let scan = text(run(
        Command::new("ssh-keyscan").args(["-T", "10", "-p", &port.to_string(), "-t", kind, host]),
        b"",
    )?)?;
    let key = unique_provider_key(&scan, kind)?;
    println!(
        "Storage host  {host} port {port}  {kind}  {}",
        fingerprint(&key)?
    );
    approve("Compare this fingerprint with the provider's independent publication. Exact match?")?;
    Ok(key)
}

fn unique_provider_key(scan: &str, kind: &str) -> Result<String> {
    let keys = scan
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let tokens: Vec<_> = l.split_whitespace().collect();
            (tokens.len() == 3).then(|| tokens[1..].join(" "))
        })
        .collect::<BTreeSet<_>>();
    require(
        keys.len() == 1,
        "Missing or inconsistent provider SSH host keys.",
    )?;
    let key = keys.into_iter().next().ok_or("missing provider key")?;
    valid(&format!("ssh-{kind} [A-Za-z0-9+/=]+"), &key)?;
    Ok(key)
}

pub(super) fn check_relay(address: &str, host: &str) -> Result<()> {
    let response = tailscale_query(
        address,
        &["id -un && hostname -s && test -x /run/current-system/sw/bin/backup-enroll-relay"],
    )?;
    require(
        response.lines().eq(["admin", host]),
        "Check the Tailscale destination, logical hostname and installed relay.",
    )
}

// The machine pin is local to host administration. A replacement machine
// must be verified independently and must not alter signed backup evidence.
pub(crate) fn pin_machine(cfg: &mut Value, profile: &Path, action: &str) -> Result<()> {
    let mut file = profile.as_os_str().to_owned();
    file.push(".machine-id");
    let path = PathBuf::from(file);
    let id = if path.try_exists()? {
        require(
            path.symlink_metadata()?.is_file(),
            "Expected a regular machine pin file",
        )?;
        fs::read_to_string(&path)?.trim().to_owned()
    } else if action == "setup" {
        let expected = s(&cfg["trust"]["host"])?;
        let response = tailscale_query(
            s(&cfg["hostAddress"])?,
            &["id -un && hostname -s && cat /etc/machine-id && cat /etc/incus-platform.json"],
        )?;
        let mut fields = response.splitn(4, '\n');
        require(
            fields.next() == Some("admin") && fields.next() == Some(expected),
            "Unexpected admin account or logical host.",
        )?;
        let id = hexid(fields.next().ok_or("Missing machine ID")?, 32)?;
        let platform = decode(fields.next().ok_or("Missing host management manifest")?)?;
        require(
            platform["protocol"] == 1 && platform["host"] == expected && id != "0".repeat(32),
            "Host management protocol or platform identity mismatch",
        )?;
        println!("Host {expected}    Machine ID {id}");
        approve("Does this match cat /etc/machine-id on the independent host console?")?;
        save_new(&path, id.as_bytes())?;
        id.to_owned()
    } else if matches!(action, "doctor" | "generations" | "pending") {
        return Ok(());
    } else {
        return Err("Missing machine pin. Run deploy host setup on this workstation and compare the machine ID with the independent host console.".into());
    };
    cfg["machineId"] = json!(hexid(&id, 32).map_err(|_| {
        "Malformed machine pin. Check the saved machine ID against the independent host console."
    })?);
    Ok(())
}

pub(super) fn pending(address: &str) -> Result<String> {
    let result = tailscale_query(address, &[RELAY, "--list"])?;
    let services = result.lines().map(name).collect::<Result<BTreeSet<_>>>()?;
    require(
        !services.is_empty(),
        "No active sessions. Start enrollment on the host first.",
    )?;
    println!("Choose the enrollment session you started on the host.");
    let rows = services
        .into_iter()
        .map(|service| json!({"id":service}))
        .collect::<Vec<_>>();
    choose(
        "Active host sessions",
        &rows.iter().collect::<Vec<_>>(),
        "id",
    )
}

fn public_profile(cfg: &Value) -> Result<Vec<u8>> {
    let mut v = cfg.clone();
    v.as_object_mut()
        .ok_or("invalid profile")?
        .remove("signingKey");
    fields(&v, "trust hostAddress storageKey maintenanceItem")?;
    vault_json(&v)
}

fn document_id(vault: &str, rows: &Value, title: &str) -> Result<Option<String>> {
    let mut matches = list(rows)?.iter().filter(|r| r["title"] == title);
    let Some(row) = matches.next() else {
        return Ok(None);
    };
    require(
        matches.next().is_none(),
        "Multiple documents with the same title. Reconcile them in 1Password.",
    )?;
    require(
        row["vault"]["id"] == vault && row["category"] == "DOCUMENT",
        "Document name is occupied by an unexpected item. Nothing overwritten.",
    )?;
    Ok(Some(item_id(&row["id"])?.to_owned()))
}

pub(super) fn escrow_profile(cfg: &Value) -> Result<()> {
    let vault = s(&cfg["trust"]["vault"])?;
    let bytes = public_profile(cfg)?;
    let title = document_title(cfg)?;
    store_document(vault, &title, &bytes)
}

// A profile is immutable. Existing unqualified lab
// documents remain available to older workstation versions.
fn store_document(vault: &str, title: &str, bytes: &[u8]) -> Result<()> {
    let find = || document_id(vault, &items(vault)?, title);
    let id = match find()? {
        Some(id) => id,
        None => {
            run(
                Command::new("op").args([
                    "document",
                    "create",
                    "-",
                    "--vault",
                    vault,
                    "--title",
                    title,
                    "--file-name",
                    title,
                ]),
                bytes,
            )?;
            find()?.ok_or("Document not yet visible. Check 1Password before retrying.")?
        }
    };
    let saved = get_document(vault, &id)?;
    require(
        saved == decode(bytes)?,
        "The 1Password document differs from the local content. Nothing overwritten.",
    )?;
    println!("Verified {title} in vault {vault} by independent readback.");
    Ok(())
}

fn get_document(vault: &str, id: &str) -> Result<Value> {
    decode(run(
        Command::new("op").args(["document", "get", id, "--vault", vault]),
        b"",
    )?)
}

fn save_profile(path: &Path, cfg: &Value) -> Result<()> {
    save_new(path, &public_profile(cfg)?)
}
fn save_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    private_dir(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub(super) fn setup(path: &Path, work: &Path) -> Result<()> {
    terminal()?;
    require(
        !path.try_exists()?,
        "Profile already exists. Use init with a new path to review a change.",
    )?;
    println!("1/4  Choose a recovery vault and two distinct Ed25519 SSH Key items.\nCreate the keys in 1Password first and enable them for its SSH agent.");
    let vaults = decode(run(
        Command::new("op").args(["vault", "list", "--format=json"]),
        b"",
    )?)?;
    let vault = choose(
        "Recovery vault",
        &list(&vaults)?.iter().collect::<Vec<_>>(),
        "name",
    )?;
    let rows = items(&vault)?;
    let mut keys = list(&rows)?
        .iter()
        .filter(|r| r["category"] == "SSH_KEY")
        .collect::<Vec<_>>();
    let mut identity = |role: &str| -> Result<(String, String)> {
        let item = choose(role, &keys, "title")?;
        keys.retain(|k| k["id"] != item);
        let key = public_field(&vault, &item)?;
        println!("{role} {}", fingerprint(&key)?);
        Ok((item, key))
    };
    let (storage_item, storage_key) = identity("Storage administrator")?;
    let (_, signer) = identity("Receipt signer")?;
    require(
        storage_key != signer,
        "Use different storage and signing keys.",
    )?;
    approve("Checked both identities against your independently trusted records?")?;
    let mut cfg = json!({"trust":{"vault":vault},"storageKey":storage_key,"maintenanceItem":storage_item,"signingKey":signer});
    select_keys(&cfg, work)?;
    println!("2/4  Configure the destination. The logical hostname stays stable across host loss.");
    let logical = prompt("Logical Incus hostname > ")?;
    name(&logical)?;
    let address = prompt("Tailscale destination > ")?;
    valid(ADDRESS, &address)?;
    let storage = prompt("Storage Box login (user@host) > ")?;
    let host = endpoint(&storage)?;
    println!("3/4  Verify both provider keys before authorizing SSH access.");
    let trust = json!({"host":logical,"storage":storage,"vault":vault,"signer":signer,"pin22":provider_pin(host,22)?,"pin23":provider_pin(host,23)?});
    validate_trust(&trust)?;
    cfg["trust"] = trust.clone();
    cfg["hostAddress"] = json!(address);
    let transport = transport(&trust, work)?;
    require(
        text(storage_command(&transport, &storage, "pwd")?)?.trim() == "/home",
        "Unexpected Storage Box login root.",
    )?;
    println!("4/4  Public NixOS trust settings. Review before installation.\nservices.incusBackup.perInstance.enrollment.trust = {{");
    for field in ["host", "storage", "vault", "signer", "pin22", "pin23"] {
        println!("  {field} = {};", trust[field]);
    }
    println!("}};");
    if yes("Check Tailscale SSH now (requires installed relay)?")? {
        check_relay(&address, &logical)?;
    } else {
        println!("Relay unchecked. Verify it after installing the trust configuration.")
    }
    approve(&format!(
        "Save the public profile for {logical} at {} and in 1Password vault {vault} as {}?",
        path.display(),
        document_title(&cfg)?
    ))?;
    save_profile(path, &cfg)?;
    println!("Saved local profile. {}", path.display());
    escrow_profile(&cfg).inspect_err(|_|eprintln!("Local profile retained. Check the vault before retrying with backup-admin profile escrow [PROFILE.json]."))?;
    println!("Use backup-admin check-profile after installing the relay.");
    if yes(
        "Is this a disposable test vault, and should I create, read and archive a synthetic item?",
    )? {
        maintenance::drill(&["--test-vault".to_owned(), vault])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_document_must_be_unique_and_in_the_expected_vault() -> Result<()> {
        let title = document_title(&json!({"trust":{"host":"lab"}}))?;
        let profile_document = |vault: &str, rows: &Value| document_id(vault, rows, &title);
        let id = "i".repeat(26);
        let doc = json!({"title":title,"category":"DOCUMENT","id":id,"vault":{"id":"vault"}});
        assert_eq!(profile_document("vault", &json!([]))?, None);
        assert_eq!(profile_document("vault", &json!([doc]))?, Some(id));
        assert!(profile_document("other", &json!([doc])).is_err());
        assert!(profile_document("vault", &json!([doc, doc])).is_err());
        assert!(profile_document("vault", &json!([{"title":title,"category":"SSH_KEY"}])).is_err());
        Ok(())
    }

    #[test]
    fn provider_scans_must_agree_on_one_requested_key() -> Result<()> {
        let line = "host ssh-ed25519 abc";
        assert_eq!(
            unique_provider_key(&format!("{line}\n{line}"), "ed25519")?,
            "ssh-ed25519 abc"
        );
        assert!(unique_provider_key(line, "rsa").is_err());
        assert!(unique_provider_key(&format!("{line}\nhost ssh-ed25519 def"), "ed25519").is_err());
        assert!(unique_provider_key("", "ed25519").is_err());
        Ok(())
    }
    #[test]
    fn profile_is_public_pretty_and_no_clobber() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("profile.json");
        let key = |c: &str| format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", c.repeat(43));
        let cfg = json!({
            "trust":{"host":"lab",
            "storage":"test@box",
            "vault":"a".repeat(26),"pin22":key("b"),"pin23":key("c"),
            "signer":key("a")},"storageKey":key("d"),"maintenanceItem":"b".repeat(26),"hostAddress":"lab","signingKey":key("a")
        });
        save_profile(&path, &cfg)?;
        let bytes = fs::read_to_string(&path)?;
        assert!(
            bytes.starts_with("{\n  ") && bytes.ends_with('\n') && !bytes.contains("signingKey")
        );
        assert_eq!(profile(&path)?, cfg);
        assert!(save_profile(&path, &json!({})).is_err());
        assert!(save_profile(&path, &cfg).is_err());
        let mut bad = decode(bytes)?;
        bad["storageKey"] = bad["trust"]["signer"].clone();
        fs::write(&path, encode(&bad))?;
        assert!(profile(&path).is_err());
        Ok(())
    }
}
