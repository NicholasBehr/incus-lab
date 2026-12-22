use super::*;
pub(super) fn transport(trust: &Value, work: &Path) -> Result<Vec<String>> {
    let pins = work.join("storage");
    fs::write(&pins, known(trust, 23)?)?;
    Ok(ssh(&work.join("storageKey.pub"), &pins, 23, true))
}
pub(crate) fn storage_command(transport: &[String], storage: &str, cmd: &str) -> Result<Vec<u8>> {
    let (status, bytes, _) = capture(
        command(transport).args([storage, cmd]),
        b"",
        4 * 1024 * 1024,
        120,
    )?;
    require(status == 0, "Storage Box SSH command failed")?;
    Ok(bytes)
}

// Borg 1.4 writes INI, with a multi-line encrypted key. Refuse ambiguous
// sections or repeated options instead of accepting the first matching ID.
pub(super) fn repository_config(src: &str) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::<String, String>::new();
    let mut in_repo = false;
    let mut seen = false;
    let mut key = None;
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
            continue;
        }
        if trimmed.starts_with('[') {
            require(trimmed.ends_with(']'), "malformed Borg section")?;
            require(
                trimmed != "[DEFAULT]",
                "unexpected inherited repository settings",
            )?;
            in_repo = trimmed == "[repository]";
            if in_repo {
                require(!seen, "duplicate repository section")?;
                seen = true;
            }
            key = None;
            continue;
        }
        if !in_repo {
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            require(
                key.as_deref() == Some("key"),
                "invalid repository continuation",
            )?;
            result
                .get_mut("key")
                .ok_or("missing key")?
                .push_str(trimmed);
            continue;
        }
        let (k, v) = trimmed
            .split_once(['=', ':'])
            .ok_or("invalid Borg configuration")?;
        let k = k.trim().to_ascii_lowercase();
        require(
            result.insert(k.clone(), v.trim().to_owned()).is_none(),
            "duplicate repository option",
        )?;
        key = Some(k);
    }
    require(seen, "missing repository section")?;
    Ok(result)
}

pub fn storage_config(remote: &impl Fn(&str) -> Result<Vec<u8>>, path: &str) -> Result<String> {
    let repo = repository_config(&text(remote(&format!("cat {path}/config"))?)?)?;
    if let Some(value) = repo.get("append_only") {
        require(
            matches!(
                value.to_ascii_lowercase().as_str(),
                "0" | "no" | "false" | "off"
            ),
            "repository flag masks writer enforcement",
        )?;
    }
    Ok(hexid(repo.get("id").ok_or("missing repository ID")?, 64)?.to_owned())
}
pub fn transaction(remote: &impl Fn(&str) -> Result<Vec<u8>>, path: &str) -> Result<i64> {
    if !text(remote(&format!("ls {path}"))?)?
        .split_whitespace()
        .any(|v| v == "transactions")
    {
        return Ok(-1);
    }
    let mut last = -1;
    for line in text(remote(&format!("cat {path}/transactions"))?)?.lines() {
        let (id, when) = line
            .strip_prefix("transaction ")
            .and_then(|v| v.split_once(", UTC time "))
            .ok_or("invalid transaction log")?;
        require(
            !when.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
            "invalid transaction log",
        )?;
        let current = id.parse::<i64>()?;
        require(current > last, "invalid transaction log")?;
        last = current;
    }
    require(last >= 0, "empty transaction log")?;
    Ok(last)
}
pub fn check_access(
    remote: &impl Fn(&str) -> Result<Vec<u8>>,
    req: &Value,
    work: &Path,
) -> Result<()> {
    maintenance::verify_entry(
        &remote("cat .ssh/authorized_keys")?,
        req,
        s(&req["writer"])?,
        work,
    )?;
    require(
        text(remote("pwd")?)?.trim() == "/home",
        "unexpected storage login root",
    )
}
pub(super) fn writer_instructions(
    remote: &impl Fn(&str) -> Result<Vec<u8>>,
    req: &Value,
) -> Result<()> {
    let entries = remote("cat .ssh/authorized_keys")?;
    let writer = public(s(&req["writer"])?)?;
    let key = writer.split_once(' ').ok_or("invalid writer")?.1.as_bytes();
    if entries.windows(key.len()).any(|w| w == key) {
        println!("Writer key present. The exact restrictions will be checked before release.");
        return Ok(());
    }
    maintenance::revoked(&entries, writer)?;
    println!("Install this new restricted writer once on port 23 before continuing.");
    println!("restrict,command=\"borg-1.4 serve --append-only --restrict-to-repository /home/borg/{}\" {writer}",basename(req)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_global_append_only_and_ambiguous_ids() -> Result<()> {
        let id = "f".repeat(64);
        let base = format!("[repository]\nid = {id}\nkey = abc\n   def=\n");
        let read = |extra: &str| {
            storage_config(&|_| Ok(format!("{base}{extra}").into_bytes()), "borg/test")
        };
        assert_eq!(read("append_only = False")?, id);
        assert_eq!(repository_config(&base)?["key"], "abcdef=");
        for line in [
            "append_only = true",
            "[DEFAULT]\nappend_only = true",
            "append_only = unknown",
            "id = 1",
            "[repository]",
            " APPEND_ONLY = false\nappend_only = 1",
        ] {
            assert!(read(line).is_err());
        }
        Ok(())
    }
    #[test]
    fn transactions_must_be_strictly_increasing() -> Result<()> {
        let read = |data: &str| {
            transaction(
                &|cmd| {
                    Ok(if cmd.starts_with("ls ") {
                        b"transactions".to_vec()
                    } else {
                        data.as_bytes().to_vec()
                    })
                },
                "borg/test",
            )
        };
        assert_eq!(
            read("transaction 0, UTC time now\ntransaction 2, UTC time then\n")?,
            2
        );
        for log in [
            "",
            "transaction 2, UTC time now\ntransaction 2, UTC time then",
            "transaction 1, UTC time now\ntransaction 0, UTC time then",
            "transaction 1",
        ] {
            assert!(read(log).is_err())
        }
        assert_eq!(transaction(&|_| Ok(vec![]), "borg/test")?, -1);
        Ok(())
    }
}
