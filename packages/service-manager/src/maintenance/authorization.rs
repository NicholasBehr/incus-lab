//! Edit one reviewed forced command under the provider-side SFTP lock.
use crate::protocol::*;
use base64::{engine::general_purpose::STANDARD, Engine};

pub(super) fn rule(req: &Value, key: &str) -> Result<String> {
    writer_rule(&basename(req)?, key)
}

fn writer_rule(repo: &str, key: &str) -> Result<String> {
    Ok(format!(
        r#"restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/{}" {}"#,
        repo,
        public(key)?
    ))
}

// A writer can appear in OpenSSH (port 23) or wrapped SSH2 (port 22)
// syntax. Never silently discard another principal or normalize their entry.
fn inspect(entries: &[u8], key: &str, expected: Option<&str>) -> Result<()> {
    let blob = public(key)?.split_once(' ').ok_or("missing key")?.1;
    let mut wrapped = None;
    let mut found = false;
    for line in std::str::from_utf8(entries)?.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match line {
            "---- BEGIN SSH2 PUBLIC KEY ----" => {
                require(wrapped.is_none(), "ambiguous SSH authorization")?;
                wrapped = Some(String::new())
            }
            "---- END SSH2 PUBLIC KEY ----" => {
                let encoded = wrapped.take().ok_or("ambiguous SSH authorization")?;
                require(
                    STANDARD.decode(encoded)? != STANDARD.decode(blob)?,
                    "writer also registered for port 22",
                )?;
            }
            _ => {
                if let Some(body) = &mut wrapped {
                    if !line.contains(':') {
                        body.push_str(line)
                    }
                } else if line.contains(blob) {
                    require(
                        !found && expected == Some(line),
                        "duplicate or unexpected writer authorization",
                    )?;
                    found = true;
                }
            }
        }
    }
    require(wrapped.is_none(), "incomplete SSH authorization")?;
    require(found == expected.is_some(), "missing restricted writer")
}

pub fn revoked(entries: &[u8], writer: &str) -> Result<()> {
    inspect(entries, writer, None)
}
pub fn verify_entry(entries: &[u8], req: &Value, key: &str, _work: &Path) -> Result<()> {
    inspect(entries, key, Some(&rule(req, key)?))
}

fn change(data: &[u8], req: &Value, old: Option<&str>, new: Option<&str>) -> Result<Vec<u8>> {
    require(
        !data.trim_ascii().is_empty() && data.len() <= 1048576 && !data.contains(&0),
        "Unsafe authorization file",
    )?;
    require(old != new, "Writer identity did not change")?;
    let mut result = data.to_vec();
    if let Some(key) = old {
        let expected = rule(req, key)?;
        if revoked(data, key).is_err() {
            inspect(data, key, Some(&expected))?;
            result.clear();
            for line in std::str::from_utf8(data)?.split_inclusive('\n') {
                if line.trim_end_matches(['\r', '\n']) != expected {
                    result.extend_from_slice(line.as_bytes())
                }
            }
            revoked(&result, key)?;
        }
    }
    if let Some(key) = new {
        let expected = rule(req, key)?;
        if revoked(&result, key).is_ok() {
            if !result.is_empty() && !result.ends_with(b"\n") {
                result.push(b'\n')
            }
            result.extend_from_slice(expected.as_bytes());
            result.push(b'\n');
        }
        inspect(&result, key, Some(&expected))?;
    }
    require(
        std::str::from_utf8(&result)?
            .lines()
            .map(str::trim)
            .any(|l| !l.is_empty() && !l.starts_with('#')),
        "Refusing to remove the last login",
    )?;
    require(result.len() <= 1048576, "Authorization file too large")?;
    Ok(result)
}

pub fn update(
    cfg: &Value,
    req: &Value,
    work: &Path,
    old: Option<&str>,
    new: Option<&str>,
) -> Result<()> {
    let trust = &cfg["trust"];
    let values = trust.as_object().ok_or("invalid trust")?;
    require(
        req["trust"] == *trust
            && [old, new]
                .into_iter()
                .flatten()
                .all(|key| cfg["storageKey"] != key && values.values().all(|v| v != key)),
        "Administrative identity cannot be a writer",
    )?;
    let pins = work.join("storage");
    fs::write(&pins, known(trust, 23)?)?;
    let transport = ssh(&work.join("storageKey.pub"), &pins, 23, true);
    let account = s(&trust["storage"])?;
    let remote = |cmd: &str| run(command(&transport).args([account, cmd]), b"");
    let batch = |cmd: &str| {
        run(
            Command::new("sftp")
                .args(["-b", "-", "-F", "/dev/null", "-P", "23"])
                .args(&transport[6..])
                .arg(account),
            cmd.as_bytes(),
        )
    };
    let path = ".ssh/authorized_keys";
    require(
        remote("pwd")?.trim_ascii() == b"/home",
        "Unexpected Storage Box root",
    )?;
    let read = || remote(&format!("cat {path}"));
    let before = read()?;
    let after = change(&before, req, old, new)?;
    if after == before {
        println!("Writer authorization already matches. No file change.");
        return Ok(());
    }
    println!("Storage Box {account}  •  {}", basename(req)?);
    if let Some(key) = old {
        println!("Remove {}", rule(req, key)?)
    }
    if let Some(key) = new {
        println!("Install {}", rule(req, key)?)
    }
    approve("No other key editors active? Apply this restricted writer change on port 23?")?;
    replace(work, &before, &after, remote, batch)
}

fn replace(
    work: &Path,
    before: &[u8],
    after: &[u8],
    remote: impl Fn(&str) -> Result<Vec<u8>>,
    batch: impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<()> {
    let path = ".ssh/authorized_keys";
    let read = || remote(&format!("cat {path}"));
    let lock = ".ssh/backup-console.lock";
    batch(&format!("mkdir {lock}\n")).map_err(|_| {
        format!("Could not acquire {lock}. Check SFTP access and any interrupted editor.")
    })?;
    let temp = format!("{lock}/candidate");
    let result = (|| -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(work)?;
        file.write_all(after)?;
        let escaped = file
            .path()
            .to_str()
            .ok_or("Invalid temporary directory")?
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        require(
            !escaped.contains(['\r', '\n']),
            "Invalid temporary directory",
        )?;
        batch(&format!("put \"{escaped}\" {temp}\nchmod 600 {temp}\n"))?;
        require(
            remote(&format!("cat {temp}"))? == after && read()? == before,
            "Storage authorization changed during review. No replacement attempted.",
        )?;
        // Only allow atomic replacement. Never fall back to truncating in place.
        batch(&format!("rename {temp} {path}\n"))?;
        require(
            read()? == after,
            "Authorization readback differs. Inspect before retrying.",
        )
    })();
    let cleanup = batch(&format!("-rm {temp}\nrmdir {lock}\n"));
    result.map_err(|e| format!("{e} Inspect {path} before retrying. No automatic rollback."))?;
    cleanup.map_err(|_| format!("Inspect {lock} after failed SFTP cleanup."))?;
    println!("Verified the complete authorization file using a fresh administrator connection.");
    Ok(())
}

pub fn check_entry(repo: &str, key: &str, entries: &str) -> Result<()> {
    let (service, suffix) = repo.rsplit_once('-').ok_or("missing repository suffix")?;
    name(service)?;
    hexid(suffix, 12)?;
    let mut fields = key.split_ascii_whitespace();
    require(
        key.lines().count() == 1 && fields.next() == Some("ssh-ed25519"),
        "expected one Ed25519 public key",
    )?;
    let key = format!("ssh-ed25519 {}", fields.next().ok_or("missing key data")?);
    inspect(entries.as_bytes(), &key, Some(&writer_rule(repo, &key)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    const WRITER: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const OTHER: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    #[test]
    fn safe_writer_replacement() -> Result<()> {
        let req = json!({"name":"test","id":"a".repeat(32)});
        let original = b"# unrelated\r\nadmin\r\n";
        let added = change(original, &req, None, Some(WRITER))?;
        assert_eq!(change(&added, &req, None, Some(WRITER))?, added);
        let replaced = change(&added, &req, Some(WRITER), Some(OTHER))?;
        revoked(&replaced, WRITER)?;
        assert_eq!(change(&replaced, &req, Some(OTHER), None)?, original);
        assert!(change(&added.repeat(2), &req, Some(WRITER), None).is_err());
        assert!(change(WRITER.as_bytes(), &req, None, Some(WRITER)).is_err());
        assert!(change(rule(&req, WRITER)?.as_bytes(), &req, Some(WRITER), None).is_err());
        Ok(())
    }
    #[test]
    fn port_22_or_incomplete_key_denied() {
        let key = WRITER.split_once(' ').unwrap().1;
        let wrapped = format!(
            "---- BEGIN SSH2 PUBLIC KEY ----\nComment: old\n{}\n{}\n---- END SSH2 PUBLIC KEY ----",
            &key[..32],
            &key[32..]
        );
        assert!(revoked(wrapped.as_bytes(), WRITER).is_err());
        assert!(revoked(wrapped.as_bytes(), OTHER).is_ok());
        assert!(revoked(b"---- BEGIN SSH2 PUBLIC KEY ----", OTHER).is_err());
    }

    #[test]
    fn reject_ambiguous_writer_placement() -> Result<()> {
        let req = json!({"name":"test","id":"a".repeat(32)});
        let rule = rule(&req, WRITER)?;
        let key = WRITER.split_once(' ').unwrap().1;
        let wrapped =
            format!("---- BEGIN SSH2 PUBLIC KEY ----\n{key}\n---- END SSH2 PUBLIC KEY ----");
        for entries in [
            String::new(),
            format!("{rule}\n{wrapped}"),
            format!("{rule}\n{WRITER}"),
            wrapped,
            rule.replace("--append-only", "--other"),
            rule.replace("test-", "other-"),
        ] {
            assert!(change(entries.as_bytes(), &req, None, Some(WRITER)).is_err());
        }
        Ok(())
    }

    #[test]
    fn concurrent_edits_and_failed_replacements_do_not_trigger_rollback() -> Result<()> {
        use std::cell::{Cell, RefCell};
        let tmp = tempfile::tempdir()?;
        for problem in ["drift", "readback", "rename", "none"] {
            let calls = RefCell::new(Vec::new());
            let reads = Cell::new(0);
            let remote = |cmd: &str| -> Result<Vec<u8>> {
                if cmd.ends_with("candidate") {
                    return Ok(b"new".to_vec());
                }
                reads.set(reads.get() + 1);
                Ok(match (reads.get(), problem) {
                    (1, "drift") | (2, "readback") => b"changed".to_vec(),
                    (1, _) => b"original".to_vec(),
                    _ => b"new".to_vec(),
                })
            };
            let batch = |cmd: &str| -> Result<Vec<u8>> {
                let op = cmd.split_whitespace().next().unwrap();
                calls.borrow_mut().push(op.to_owned());
                if op == "put" {
                    assert_eq!(fs::read(cmd.split('"').nth(1).unwrap())?, b"new");
                }
                require(op != "rename" || problem != "rename", "unsupported")?;
                Ok(vec![])
            };
            let result = replace(tmp.path(), b"original", b"new", remote, batch);
            assert_eq!(result.is_ok(), problem == "none");
            let ops = calls.into_inner();
            if problem == "drift" {
                assert_eq!(ops, ["mkdir", "put", "-rm"])
            } else {
                assert_eq!(ops, ["mkdir", "put", "rename", "-rm"])
            }
        }
        Ok(())
    }
}
