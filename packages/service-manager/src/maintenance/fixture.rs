//! All repositories and credentials in these checks are generated locally.
use super::*;
use zeroize::Zeroizing;

fn bytes(n: usize) -> Result<Vec<u8>> {
    let mut data = vec![0; n];
    fs::File::open("/dev/urandom")?.read_exact(&mut data)?;
    Ok(data)
}

fn copy_fixture(src: &Path, dst: &Path, skip_data: bool) -> Result<()> {
    fs::create_dir(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !skip_data || entry.file_name() != "data" {
                copy_fixture(&path, &to, false)?
            }
        } else {
            require(kind.is_file(), "unexpected fixture file")?;
            fs::copy(path, to)?;
        }
    }
    Ok(())
}

fn escrow(vault: Option<&str>, payload: &Value) -> Result<Value> {
    let Some(vault) = vault else {
        println!("Escrow           simulated with a JSON round trip");
        return decode(encode(payload));
    };
    valid("[a-z0-9]{26}", vault)?;
    let title = format!("backup-admin synthetic drill {}", random(10)?);
    println!("Creating {title} in test vault {vault}");
    let template = json!({"title":title,"category":"SECURE_NOTE","fields":[{"id":"probe","label":"probe","type":"CONCEALED","value":text(workstation::vault_json(payload)?)?}]});
    let op = |args: &[&str], input: &[u8]| run(Command::new("op").arg("item").args(args), input);
    // On a lost reply never retry creation or choose an item by title.
    let created = decode(op(
        &["create", "-", "--vault", vault, "--format=json"],
        &Zeroizing::new(workstation::vault_json(&template)?),
    )?)?;
    let item = s(&created["id"])?;
    require(
        created["vault"]["id"] == vault
            && created["title"] == title
            && matches("[a-z0-9]{26}", item),
        "unexpected test item identity",
    )?;
    let result = (|| -> Result<Value> {
        let saved = decode(op(&["get", item, "--vault", vault, "--format=json"], b"")?)?;
        require(
            saved["id"] == item && saved["vault"]["id"] == vault && saved["title"] == title,
            "vault readback mismatch",
        )?;
        let mut fields = list(&saved["fields"])?
            .iter()
            .filter(|f| f["label"] == "probe");
        let field = fields.next().ok_or("missing test field")?;
        require(
            fields.next().is_none() && field["type"] == "CONCEALED",
            "unexpected test field",
        )?;
        decode(s(&field["value"])?)
    })();
    op(&["delete", item, "--archive", "--vault", vault], b"")
        .map_err(|_| format!("Failed to archive synthetic item {item} in test vault {vault}"))?;
    println!("Escrow           synthetic test item archived");
    result
}

fn remove_repokey(path: &Path) -> Result<()> {
    let config = fs::read_to_string(path)?;
    let mut kept = String::new();
    let mut repository = false;
    let mut in_key = false;
    let mut found = false;
    for line in config.lines() {
        if in_key && line.starts_with([' ', '\t']) {
            continue;
        }
        if line.starts_with('[') {
            repository = line == "[repository]"
        }
        in_key = repository && line.split_once('=').is_some_and(|(k, _)| k.trim() == "key");
        if in_key {
            found = true
        } else {
            kept.push_str(line);
            kept.push('\n')
        }
    }
    require(found, "missing repokey")?;
    fs::write(path, kept)?;
    Ok(())
}

pub fn drill(args: &[String]) -> Result<()> {
    let vault = match args {
        [] => None,
        [flag, v] if flag == "--test-vault" => Some(v.as_str()),
        _ => return Err("usage: self-test [--test-vault VAULT_ID]".into()),
    };
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let repo = root.join("repo");
    let target = format!("ssh://fixture.invalid{}", repo.display());
    // Borg supplies arbitrary ssh arguments after $1. Ignore them completely.
    let transport = [
        "sh",
        "-c",
        r#"exec borg serve --append-only --restrict-to-repository "$1""#,
        "fixture",
        repo.to_str().ok_or("invalid test path")?,
    ]
    .map(String::from);
    let password = Zeroizing::new(random(32)?);
    let writer = Borg {
        base: &root.join("writer"),
        transport: &transport,
        password: &password,
    };
    writer.call(&["init", "--encryption=repokey-blake2", &target], b"")?;
    let log = repo.join("transactions");
    let before = if log.try_exists()? {
        fs::read(&log)?
    } else {
        vec![]
    };
    let probe = bytes(16384)?;
    writer.call(
        &[
            "create",
            "--stdin-name",
            "probe",
            &format!("{target}::probe"),
            "-",
        ],
        &probe,
    )?;
    let after = fs::read(&log)?;
    let added = after
        .strip_prefix(before.as_slice())
        .ok_or("transaction log replaced")?;
    let tx = std::str::from_utf8(added)?
        .strip_prefix("transaction ")
        .and_then(|line| line.split_once(','));
    require(
        tx.is_some_and(|(id, _)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())),
        "missing append-only transaction",
    )?;
    println!("Borg             fresh append-only transaction observed");
    let (id, archives) = writer.inventory(&target, None)?;
    require(
        archives.len() == 1 && archives.contains_key("probe"),
        "unexpected archive",
    )?;
    let key = text(writer.call(&["key", "export", &target, "-"], b"")?)?;
    let payload = json!({"repo":id,"key":key,"password":password.as_str()});
    let saved = escrow(vault, &payload)?;
    require(saved == payload, "escrow mismatch")?;
    let copy = root.join("restore");
    copy_fixture(&repo, &copy, false)?;
    remove_repokey(&copy.join("config"))?;
    let target = copy.to_str().ok_or("invalid test path")?;
    let reader = Borg {
        base: &root.join("reader"),
        transport: &[],
        password: s(&saved["password"])?,
    };
    reader.call(
        &["key", "import", target, "-"],
        s(&saved["key"])?.as_bytes(),
    )?;
    require(
        reader.inventory(target, Some(&id))?.1 == archives,
        "identity mismatch",
    )?;
    let data = reader.call(
        &["extract", "--stdout", &format!("{target}::probe"), "probe"],
        b"",
    )?;
    require(data == probe, "recovery mismatch")?;
    println!("Recovery         fresh client, imported key, archive ID and bytes verified");
    Ok(())
}

fn segments(root: &Path) -> Result<Vec<PathBuf>> {
    let mut segments = vec![];
    for dir in fs::read_dir(root.join("data"))? {
        for file in fs::read_dir(dir?.path())? {
            segments.push(file?.path())
        }
    }
    Ok(segments)
}

pub fn rehearse() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo = root.join("fixture");
    let target = repo.to_str().ok_or("invalid test path")?;
    let password = Zeroizing::new(random(32)?);
    let client = Borg {
        base: &root.join("client"),
        transport: &[],
        password: &password,
    };
    let size = || -> Result<u64> {
        segments(&repo)?
            .iter()
            .map(|p| Ok(p.metadata()?.len()))
            .sum()
    };
    client.call(&["init", "--encryption=repokey-blake2", target], b"")?;
    let image = bytes(8192)?;
    let kept = bytes(16384)?;
    let removed = bytes(1048576)?;
    for (name, data) in [("image", &image), ("current", &kept), ("old", &removed)] {
        client.call(&["create", &format!("{target}::{name}"), "-"], data)?;
    }
    let (identity, before) = client.inventory(target, None)?;
    let time = now();
    let mut previous = Audit {
        inventory: Inventory {
            repository: identity.clone(),
            time,
            transaction: 1,
            archives: before.clone(),
            ..Default::default()
        },
        review: Review {
            drill: time,
            full_check: time,
            free_bytes: 2,
            reserve_bytes: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    // Preserve the pre-deletion manifest and segment boundary independently.
    let rollback = root.join("rollback");
    copy_fixture(&repo, &rollback, true)?;
    let old = segments(&repo)?;
    client.call(&["delete", &format!("{target}::old")], b"")?;
    let (_, after) = client.inventory(target, Some(&identity))?;
    let mut row = previous.clone();
    row.inventory.transaction = 2;
    row.inventory.archives = after.clone();
    row.last_loss = time;
    require(
        compare(Some(&previous), &row.inventory)
            .1
            .contains(&"unexplained loss"),
        "unexpected loss accepted",
    )?;
    for file in old {
        let dest = rollback.join(file.strip_prefix(&repo)?);
        fs::create_dir_all(dest.parent().ok_or("invalid segment")?)?;
        fs::copy(file, dest)?;
    }
    let fresh = Borg {
        base: &root.join("fresh"),
        transport: &[],
        password: &password,
    };
    let restored = fresh.call(
        &[
            "extract",
            "--stdout",
            &format!("{}::old", rollback.display()),
        ],
        b"",
    )?;
    require(restored == removed, "isolated rollback failed")?;
    println!("Rollback         unexplained removal blocked, isolated old bytes recovered");
    previous
        .review
        .remove
        .push(before.get("old").ok_or("missing fixture")?.clone());
    let (lost, issues) = compare(Some(&previous), &row.inventory);
    require(
        lost == ["old"] && issues.is_empty() && !row.blockers(time).is_empty(),
        "grace period not enforced",
    )?;
    require(
        row.blockers(time + 31 * DAY).is_empty(),
        "unexpected maintenance hold",
    )?;
    require(
        after.len() == 2
            && ["image", "current"]
                .iter()
                .all(|k| after.contains_key(*k) && after.get(*k) == before.get(*k)),
        "incorrect survivors",
    )?;
    let plan = digest(encode(&json!([identity, after])));
    println!("Local fixture    {identity}\nReclaim plan     {plan}");
    approve("Compact this temporary local fixture?")?;
    client.call(&["check", "--verify-data", target], b"")?;
    require(
        client.inventory(target, Some(&identity))?.1 == after,
        "changed compact plan",
    )?;
    let start = size()?;
    let helper = std::env::var("BACKUP_ADMIN_COMPACT")?;
    let compact = |archives: &Catalog| {
        client.invoke(
            &helper,
            &["compact", "--threshold", "0", target],
            &encode(&json!({"repository":identity,"archives":archives})),
            LARGE,
            600,
        )
    };
    require(
        compact(&before).is_err() && start == size()?,
        "stale compact plan accepted or mutated fixture",
    )?;
    compact(&after)?;
    client.call(&["check", "--verify-data", target], b"")?;
    require(
        client.inventory(target, Some(&identity))?.1 == after
            && client.call(&["extract", "--stdout", &format!("{target}::image")], b"")? == image
            && client.call(&["extract", "--stdout", &format!("{target}::current")], b"")? == kept,
        "surviving identity or data changed",
    )?;
    let end = size()?;
    require(end < start, "fixture reclaimed no space")?;
    println!(
        "Reclaimed        {} segment bytes. Both survivors verified.",
        start - end
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_only_repository_key() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config");
        fs::write(
            &config,
            "[repository]\nid = test\nkey = abc\n  def\nappend_only = no\n[other]\nkey = keep\n",
        )?;
        remove_repokey(&config)?;
        assert_eq!(
            fs::read_to_string(&config)?,
            "[repository]\nid = test\nappend_only = no\n[other]\nkey = keep\n"
        );
        assert!(remove_repokey(&config).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires Borg 1.4.5 and the compact adapter, confirm temporary fixture at prompt"]
    fn local_borg() -> Result<()> {
        drill(&[])?;
        rehearse()
    }
}
