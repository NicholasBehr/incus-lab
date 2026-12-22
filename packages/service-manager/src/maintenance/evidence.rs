//! Portable signed inventory copies. Never copy credentials from the state directory.
use super::*;
use std::os::unix::fs::DirBuilderExt;

pub(super) fn state(cfg: &Value) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or("missing HOME")?;
    Ok(PathBuf::from(home)
        .join(".local/state/backup-admin")
        .join(name(s(&cfg["trust"]["host"])?)?))
}

fn audits(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = vec![];
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .ok_or("invalid file name")?
            .to_string_lossy();
        if name.starts_with("audit-") && name.ends_with(".json") {
            paths.push(path)
        }
    }
    paths.sort();
    Ok(paths)
}

pub(super) fn read(path: &Path) -> Result<Value> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    require(
        file.metadata()?.is_file(),
        "missing or linked evidence file",
    )?;
    let mut contents = vec![];
    file.read_to_end(&mut contents)?;
    decode(contents)
}

#[derive(Default)]
pub(super) struct History {
    pub prior: Option<Audit>,
    pub head: Option<String>,
}

pub(super) fn history(root: &Path, trust: &Value, sid: &str) -> Result<History> {
    let mut chain = History::default();
    let identity = digest(encode(trust));
    for (idx, file) in audits(root)?.into_iter().enumerate() {
        let sequence = idx as u64 + 1;
        require(
            file == root.join(format!("audit-{sequence:08}.json")),
            "missing independent audit record",
        )?;
        let envelope = read(&file)?;
        let row: Audit =
            serde_json::from_value(verify(&envelope, "inventory-v1", s(&trust["signer"])?)?)?;
        require(
            row.parent == chain.head
                && row.inventory.service == sid
                && row.inventory.trust == identity
                && row.sequence == sequence,
            "wrong audit chain or profile",
        )?;
        chain.head = Some(digest(encode(&envelope)));
        chain.prior = Some(row);
    }
    Ok(chain)
}

pub(super) fn check(cfg: &Value, sid: &str, root: &Path) -> Result<String> {
    let trust = &cfg["trust"];
    let record = read(&root.join("receipt.json"))?;
    let proof = receipt(
        &record,
        trust,
        s(&record["message"]["body"]["request"]["name"])?,
    )?;
    let chain = history(root, trust, sid)?;
    let latest = chain.prior.ok_or("no signed audit")?.inventory;
    require(
        latest.repository == proof["repository"]
            && latest.item == proof["item"]
            && latest.profile == digest(encode(cfg))
            && latest.writer == digest(encode(&proof["request"]["writer"]))
            && proof["request"]["id"] == sid,
        "audit and enrollment identity differ",
    )?;
    chain.head.ok_or_else(|| "no signed audit".into())
}

pub fn copy(
    cfg: &Value,
    sid: &str,
    folder: &Path,
    importing: bool,
    expected: Option<&str>,
) -> Result<()> {
    let local = state(cfg)?.join(hexid(sid, 32)?);
    let (source, target) = if importing {
        (folder, local.as_path())
    } else {
        (local.as_path(), folder)
    };
    copy_records(cfg, sid, source, target, importing, expected)
}

fn copy_records(
    cfg: &Value,
    sid: &str,
    source: &Path,
    target: &Path,
    importing: bool,
    expected: Option<&str>,
) -> Result<()> {
    require(
        !target.try_exists()?,
        "Destination exists. Use a fresh destination.",
    )?;
    let parent = target.parent().ok_or("missing destination parent")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    for path in std::iter::once(source.join("receipt.json")).chain(audits(source)?) {
        save(
            &stage
                .path()
                .join(path.file_name().ok_or("invalid file name")?),
            &read(&path)?,
        )?;
    }
    let head = check(cfg, sid, stage.path())?;
    require(
        head == check(cfg, sid, source)?,
        "source changed while copying",
    )?;
    if importing {
        require(
            head == hexid(expected.ok_or("missing independent digest")?, 64)?,
            "wrong independent audit digest",
        )?
    }
    require(!target.try_exists()?, "destination changed")?;
    fs::rename(stage.path(), target)?;
    let _ = stage.keep();
    fs::File::open(parent)?.sync_all()?;
    require(check(cfg, sid, target)? == head, "evidence readback failed")?;
    println!(
        "Verified signed evidence {}\nKeep this digest independently {head}",
        target.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_and_linked_records_are_rejected() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("audit-00000002.json");
        fs::write(&path, b"{}")?;
        assert!(history(tmp.path(), &json!({}), "test").is_err());
        let link = tmp.path().join("receipt.json");
        std::os::unix::fs::symlink(&path, &link)?;
        assert!(read(&link).is_err());
        Ok(())
    }

    #[test]
    fn linked_signatures_and_independent_digest_required() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let key = root.join("test-signer");
        run(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
                .arg(&key),
            b"",
        )?;
        let signer = fs::read_to_string(key.with_extension("pub"))?;
        let trust = json!({"signer":signer.trim()});
        let cfg = json!({"trust":trust});
        let sid = "a".repeat(32);
        let writer =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let request = json!({"v":1,"trust":trust,"name":"test","id":sid,"writer":writer,"revision":"a".repeat(40),
           "image":"b".repeat(64),"kind":"container","source":"guests/test","operation":"c".repeat(64),
           "challenge":"d".repeat(64),"expires":200,"existing":null});
        let item = "i".repeat(26);
        let repository = "e".repeat(64);
        let proof = json!({"request":request,"repository":repository,"archive":"f".repeat(64),"before":1,"after":2,
             "item":item,"issued":100,"recipient":format!("age1pq1{}","x".repeat(1952))});
        save(
            &root.join("receipt.json"),
            &signed("receipt", &proof, &key)?,
        )?;
        let mut row = Audit {
            inventory: Inventory {
                service: sid.clone(),
                repository,
                item,
                profile: digest(encode(&cfg)),
                trust: digest(encode(&trust)),
                writer: digest(encode(&json!(writer))),
                ..Default::default()
            },
            sequence: 1,
            ..Default::default()
        };
        let first = signed("inventory-v1", &json!(row), &key)?;
        save(&root.join("audit-00000001.json"), &first)?;
        row.parent = Some(digest(encode(&first)));
        row.sequence = 2;
        let mut second = signed("inventory-v1", &json!(row), &key)?;
        let path = root.join("audit-00000002.json");
        save(&path, &second)?;
        let head = digest(encode(&second));
        let export = root.join("export");
        copy_records(&cfg, &sid, root, &export, false, None)?;
        assert!(!export.join("test-signer").exists());
        let import = root.join("import");
        assert!(copy_records(&cfg, &sid, &export, &import, true, row.parent.as_deref()).is_err());
        assert!(!import.exists());
        copy_records(&cfg, &sid, &export, &import, true, Some(&head))?;
        assert_eq!(check(&cfg, &sid, &import)?, head);
        second["message"]["body"]["transaction"] = json!(42);
        save(&path, &second)?;
        assert!(history(root, &trust, &sid).is_err());
        row.parent = None;
        save(&path, &signed("inventory-v1", &json!(row), &key)?)?;
        assert!(history(root, &trust, &sid).is_err());
        Ok(())
    }
}
