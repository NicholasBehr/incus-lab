//! One immutable Document per signed head. Backfilling requires only the latest
//! complete local chain. No credentials or unrelated workstation files enter it.
use super::*;

pub(super) struct OnePassword;

pub(super) trait Documents {
    fn list(&self, vault: &str) -> Result<Value>;
    fn create(&self, vault: &str, title: &str, bytes: &[u8]) -> Result<()>;
    fn get(&self, vault: &str, id: &str) -> Result<Value>;
}
impl Documents for OnePassword {
    fn list(&self, vault: &str) -> Result<Value> {
        workstation::items(vault)
    }
    fn create(&self, vault: &str, title: &str, bytes: &[u8]) -> Result<()> {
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
        Ok(())
    }
    fn get(&self, vault: &str, id: &str) -> Result<Value> {
        decode(run(
            Command::new("op").args(["document", "get", id, "--vault", vault]),
            b"",
        )?)
    }
}

fn inventory(client: &impl Documents, vault: &str, sid: &str) -> Result<BTreeMap<usize, String>> {
    let prefix = format!("backup-evidence-{sid}-");
    let mut index = BTreeMap::new();
    for row in list(&client.list(vault)?)? {
        let Some(suffix) = s(&row["title"])?.strip_prefix(&prefix) else {
            continue;
        };
        valid(r"[0-9]{8}\.json", suffix)?;
        let sequence: usize = suffix[..8].parse()?;
        let id = workstation::item_id(&row["id"])?;
        require(
            sequence > 0
                && row["vault"]["id"] == vault
                && row["category"] == "DOCUMENT"
                && index.insert(sequence, id.into()).is_none(),
            "Duplicate or unexpected evidence item. Reconcile in 1Password.",
        )?;
    }
    Ok(index)
}

fn snapshot(root: &Path, stage: &Path) -> Result<Value> {
    let mut files = BTreeMap::new();
    for path in records(root)? {
        let filename = path
            .file_name()
            .ok_or("missing filename")?
            .to_string_lossy()
            .into_owned();
        let value = read(&path)?;
        save(&stage.join(&filename), &value)?;
        files.insert(filename, value);
    }
    Ok(json!({"version":1,"files":files}))
}

fn contents(doc: &Value, seq: usize) -> Result<&serde_json::Map<String, Value>> {
    fields(doc, "version files")?;
    let files = doc["files"].as_object().ok_or("missing evidence files")?;
    let mut count = 0;
    for key in files.keys() {
        if key.starts_with("audit-") {
            count += 1;
            require(
                key == &format!("audit-{count:08}.json"),
                "unexpected audit file",
            )?;
        } else if key != "receipt.json" {
            prior_id(key)?;
        }
    }
    require(
        doc["version"] == 1 && count == seq && files.contains_key("receipt.json"),
        "unexpected evidence document",
    )?;
    Ok(files)
}

pub(super) fn export(cfg: &Value, sid: &str, root: &Path, client: &impl Documents) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("lock"))?;
    lock.try_lock()
        .map_err(|_| "another workstation operation holds the service lock")?;
    let vault = workstation::item_id(&cfg["trust"]["vault"])?;
    // Validate exactly the public bytes to be uploaded, even if a writer
    // rotation replaces a receipt while the local state is being read.
    let stage = tempfile::tempdir()?;
    let doc = snapshot(root, stage.path())?;
    let head = check(cfg, sid, stage.path())?;
    let seq = audits(stage.path())?.len();
    let files = contents(&doc, seq)?;
    let bytes = workstation::vault_json(&doc)?;
    require(
        bytes.len() <= LARGE,
        "Evidence exceeds the vault readback limit. Export to a directory.",
    )?;
    let title = format!("backup-evidence-{sid}-{seq:08}.json");
    let mut index = inventory(client, vault, sid)?;
    // Persist intent before creating anything. An uncertain write must never
    // lead to a second create, even if the list API temporarily lags.
    let marker = root.join("evidence-escrow.json");
    let mut pinned = None;
    if marker.try_exists()? {
        let prior = read(&marker)?;
        fields(&prior, "vault sequence item digest")?;
        let n = usize::try_from(num(&prior["sequence"])?)?;
        let id = index.get(&n).ok_or(
            "Prior evidence absent or creation uncertain. Inspect 1Password before retrying.",
        )?;
        let previous = client.get(vault, id)?;
        require(
            prior["vault"] == vault
                && (prior["item"].is_null() || prior["item"] == *id)
                && prior["digest"] == digest(encode(&previous)),
            "Previously escrowed evidence changed. Inspect 1Password.",
        )?;
        pinned = Some((n, previous));
    }
    let read_document = |n, id: &str| match pinned {
        Some((p, ref previous)) if n == p => Ok(previous.clone()),
        _ => client.get(vault, id),
    };
    if let Some((&n, id)) = index.last_key_value() {
        require(
            n <= seq,
            "1Password has newer evidence. Reconcile before export.",
        )?;
        if n < seq {
            let previous = read_document(n, id)?;
            for (key, value) in contents(&previous, n)? {
                let rotated = key == "receipt.json"
                    && files
                        .iter()
                        .any(|(k, v)| k.starts_with("prior-") && v == value);
                require(
                    rotated || files.get(key) == Some(value),
                    "Conflicting 1Password evidence history. Nothing overwritten.",
                )?;
            }
        }
    }
    let mut pin = json!({"vault":vault,"sequence":seq,"item":null,"digest":digest(encode(&doc))});
    if !index.contains_key(&seq) {
        save(&marker, &pin)?;
        client.create(vault, &title, &bytes)?;
        index = inventory(client, vault, sid)?;
    }
    let id = index
        .get(&seq)
        .ok_or("Evidence not visible. Check 1Password before retrying.")?;
    require(
        index.last_key_value().map(|(n, _)| *n) == Some(seq) && read_document(seq, id)? == doc,
        "1Password evidence differs from the signed local chain. Nothing overwritten.",
    )?;
    pin["item"] = json!(id);
    save(&marker, &pin)?;
    println!("Verified {title} in 1Password by independent readback.\nKeep this digest independently {head}");
    Ok(())
}

pub(super) fn import(
    cfg: &Value,
    sid: &str,
    target: &Path,
    expected: Option<&str>,
    client: &impl Documents,
) -> Result<()> {
    require(
        !target.try_exists()?,
        "Destination exists. Use a fresh destination.",
    )?;
    let expected = hexid(expected.ok_or("missing independent digest")?, 64)?;
    let stage = latest(cfg, sid, client)?;
    copy_records(cfg, sid, stage.path(), target, true, Some(expected))
}

pub(super) fn latest(cfg: &Value, sid: &str, client: &impl Documents) -> Result<tempfile::TempDir> {
    let vault = workstation::item_id(&cfg["trust"]["vault"])?;
    let index = inventory(client, vault, sid)?;
    let (&seq, id) = index
        .last_key_value()
        .ok_or("No signed evidence in 1Password")?;
    let doc = client.get(vault, id)?;
    let stage = tempfile::tempdir()?;
    for (filename, value) in contents(&doc, seq)? {
        save(&stage.path().join(filename), value)?;
    }
    Ok(stage)
}
