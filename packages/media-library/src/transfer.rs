//! A release is invisible to the managers until a verified, no-replace rename.
use super::*;
use std::{
    collections::BTreeMap,
    ffi::CString,
    io::Read,
    os::unix::fs::{chown, MetadataExt, PermissionsExt},
    process::Stdio,
};

pub(super) fn safe(name: &str) -> bool {
    !name.chars().any(char::is_control)
        && name
            .split('/')
            .all(|p| !matches!(p, "" | "." | "..") && !p.starts_with('.'))
}

fn manifest(files: &Value) -> Result<Vec<(String, u64)>> {
    let mut result = Vec::new();
    for (i, f) in files.as_array().ok_or("missing files")?.iter().enumerate() {
        let n = string(f, "name")?;
        check(
            safe(n)
                && f["index"] == i
                && f["priority"].as_u64().is_some_and(|p| p > 0)
                && f["progress"].as_f64() == Some(1.0),
            "partial or unsafe torrent",
        )?;
        result.push((n.to_owned(), f["size"].as_u64().ok_or("invalid length")?));
    }
    let top = result.first().ok_or("empty manifest")?.0.split('/').next();
    check(
        result.iter().all(|(n, _)| n.split('/').next() == top),
        "multiple top-level paths",
    )?;
    Ok(result)
}

fn inspect(
    base: &Path,
    rel: &str,
    files: &mut BTreeMap<String, u64>,
    group: Option<u32>,
) -> Result<()> {
    let path = base.join(rel);
    let m = fs::symlink_metadata(&path)?;
    check(
        (m.uid() == 1904 && (m.is_dir() || m.is_file()))
            || (group.is_none() && m.is_file() && matches!(m.uid(), 1901 | 1902)),
        "unexpected release entry",
    )?;
    if m.is_dir() {
        for child in fs::read_dir(&path)? {
            let name = child?
                .file_name()
                .into_string()
                .map_err(|_| "invalid filename")?;
            check(safe(&name), "unexpected staging file")?;
            inspect(base, &format!("{rel}/{name}"), files, group)?;
        }
    } else {
        if group.is_some() {
            check(m.nlink() == 1, "unexpected existing link")?;
        }
        files.insert(rel.into(), m.len());
    }
    if let Some(gid) = group {
        chown(&path, None, Some(gid))?;
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(if m.is_dir() { 0o750 } else { 0o600 }),
        )?;
    }
    Ok(())
}

// Check v1 torrent pieces in index order, including boundaries spanning two files.
fn verify(stage: &Path, files: &[(String, u64)], size: u64, hashes: &Value) -> Result<()> {
    check(
        (16384..=134217728).contains(&size),
        "unsupported piece size",
    )?;
    let mut hashes = hashes.as_array().ok_or("missing piece hashes")?.iter();
    let mut buf = Vec::new();
    let mut flush = |bytes: &[u8]| -> Result<()> {
        let mut p = Command::new("sha1sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        use std::io::Write;
        p.stdin.take().unwrap().write_all(bytes)?;
        let out = p.wait_with_output()?;
        let hex = String::from_utf8(out.stdout)?;
        check(
            out.status.success()
                && hex.split_whitespace().next()
                    == Some(string_hash(hashes.next().ok_or("missing piece")?)?),
            "piece mismatch",
        )
    };
    for (name, len) in files {
        let mut file = fs::File::open(stage.join(name))?;
        let mut left = *len;
        while left > 0 {
            let count = left.min(size - buf.len() as u64);
            let n = buf.len();
            buf.resize(n + count as usize, 0);
            file.read_exact(&mut buf[n..])?;
            left -= count;
            if buf.len() as u64 == size {
                flush(&buf)?;
                buf.clear();
            }
        }
        file.sync_all()?;
    }
    if !buf.is_empty() {
        flush(&buf)?;
    }
    check(hashes.next().is_none(), "extra pieces")
}
fn publish(from: &Path, to: &Path) -> Result<()> {
    let src = CString::new(from.as_os_str().as_encoded_bytes())?;
    let dst = CString::new(to.as_os_str().as_encoded_bytes())?;
    // SAFETY: both NUL-terminated paths remain live for the entire syscall.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    fs::File::open(to.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn remove_empty(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        check(entry.file_type()?.is_dir(), "unexpected remaining file")?;
        remove_empty(&entry.path())?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}

pub fn sync(c: &Value, k: &str, t: &Value, h: &str) -> Result<()> {
    let cat = string(c, k)?;
    let root = format!("{}/{cat}", string(c, "save_root")?);
    check(
        string(t, "save_path")?.trim_end_matches('/') == root,
        "wrong category path",
    )?;
    let receipt = Path::new("receipts").join(h);
    let db = if receipt.try_exists()? {
        serde_json::from_slice(&fs::read(&receipt)?)?
    } else {
        Value::Null
    };
    if !db.is_null() {
        check(
            db["category"] == k && db["added"] == t["added_on"],
            "receipt belongs to another download",
        )?;
        if db["imported"] == true {
            if has(t, "sync-imported")
                && !STATES[..2]
                    .iter()
                    .chain(["sync-error"].iter())
                    .any(|tag| has(t, tag))
            {
                return Ok(());
            }
            return status(c, h, "sync-imported");
        }
    }
    let files = manifest(&qb(c, &format!("torrents/files?hash={h}"), &[])?)?;
    let top = files[0].0.split('/').next().unwrap();
    let single = !files[0].0.contains('/');
    check(
        string(t, "content_path")? == format!("{root}/{top}")
            || (files.len() == 1 && string(t, "content_path")? == format!("{root}/{}", files[0].0)),
        "unexpected content path",
    )?;
    let stage = Path::new("/data/.incoming").join(h);
    let dest = Path::new("/data").join(k).join("torrents").join(k);
    let published = dest.join(top);
    let private = stage.join(top);
    let mut recorded = db;
    if recorded.is_null() {
        check(!published.try_exists()?, "release collision")?;
        status(c, h, "sync-active")?;
        fs::create_dir_all(&stage)?;
        eprintln!(
            "transfer {h} starting {k} SFTP copy ({} files)",
            files.len()
        );
        api::pull(
            c,
            &format!("{}/{cat}/{top}", string(c, "sftp_root")?),
            &private,
            single,
            files.len(),
            h,
        )?;
        eprintln!("transfer {h} checking manifest and pieces");
        let mut actual = BTreeMap::new();
        inspect(
            &stage,
            top,
            &mut actual,
            Some(if k == "movies" { 1901 } else { 1902 }),
        )?;
        check(
            actual.len() == files.len() && files.iter().all(|(f, s)| actual.get(f) == Some(s)),
            "manifest mismatch",
        )?;
        let props = qb(c, &format!("torrents/properties?hash={h}"), &[])?;
        let hashes = qb(c, &format!("torrents/pieceHashes?hash={h}"), &[])?;
        verify(
            &stage,
            &files,
            props["piece_size"].as_u64().ok_or("missing piece size")?,
            &hashes,
        )?;
        let mut inodes = BTreeMap::new();
        for (name, _) in &files {
            inodes.insert(name, fs::symlink_metadata(stage.join(name))?.ino());
        }
        check(
            t["added_on"].as_u64().is_some_and(|n| n > 0),
            "missing added time",
        )?;
        recorded = json!({"category":k,"added":t["added_on"],"files":inodes,"imported":false});
        save(&receipt, &recorded)?;
    }
    let retired = stage.join(".retired");
    let mut targets = Vec::new();
    if recorded["retiring"] != true {
        if private.try_exists()? {
            // Only change owners after verification and the durable receipt.
            // An interrupted handoff is idempotent. The private parent is 0700.
            let uid = if k == "movies" { 1901 } else { 1902 };
            for (name, _) in &files {
                let path = stage.join(name);
                let m = fs::symlink_metadata(&path)?;
                check(
                    m.is_file()
                        && m.nlink() == 1
                        && recorded["files"][name] == m.ino()
                        && (m.uid() == 1904 || (m.uid() == uid && m.mode() & 0o777 == 0o444)),
                    "unsafe handoff",
                )?;
                if m.uid() != uid {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
                    chown(&path, Some(uid), None)?;
                }
            }
            publish(&private, &published)?;
            eprintln!("transfer {h} published verified {k} release");
        }
        if !has(t, "sync-complete") || has(t, "sync-error") {
            status(c, h, "sync-complete")?;
        }
    }
    let history = api::imported(c, k, h)?;
    let library = Path::new("/data/media").join(k);
    check(
        recorded["files"]
            .as_object()
            .is_some_and(|r| r.len() == files.len()),
        "changed manifest",
    )?;
    for (name, size) in &files {
        let source = Path::new("/data/torrents").join(k).join(name);
        let Some((_, target)) = history.iter().find(|(x, _)| Path::new(x) == source) else {
            return Ok(());
        };
        let inode = recorded["files"][name].as_u64().ok_or("missing inode")?;
        if recorded["retiring"] != true {
            let meta = fs::symlink_metadata(dest.join(name))?;
            check(
                meta.is_file() && inode == meta.ino(),
                "published file replaced",
            )?;
            if meta.nlink() < 2 {
                return Ok(());
            }
            check(meta.nlink() == 2, "unexpected extra link")?;
        }
        targets.push(handoff::Target {
            path: Path::new(target)
                .strip_prefix(&library)?
                .to_str()
                .ok_or("invalid import path")?
                .to_owned(),
            inode,
            size: *size,
            staged: false,
        });
    }
    if recorded["retiring"] != true {
        fs::create_dir_all(&retired)?;
        recorded["retiring"] = json!(true);
        save(&receipt, &recorded)?;
    }
    let claimed = retired.join(top);
    if recorded["claimed"] != true {
        if !claimed.try_exists()? {
            publish(&published, &claimed)?;
        }
        recorded["claimed"] = json!(true);
        save(&receipt, &recorded)?;
    }
    let mut actual = BTreeMap::new();
    if claimed.try_exists()? {
        // Recheck after taking the tree private. A retry may find fewer files.
        inspect(&retired, top, &mut actual, None)?;
        for name in actual.keys() {
            let m = fs::symlink_metadata(retired.join(name))?;
            check(
                m.is_file() && m.nlink() == 2 && recorded["files"][name] == m.ino(),
                "changed link",
            )?;
        }
    }
    for ((name, _), target) in files.iter().zip(&mut targets) {
        target.staged = actual.contains_key(name);
    }
    handoff::retire(k, &targets, || {
        for name in actual.keys() {
            let path = retired.join(name);
            fs::remove_file(&path)?;
            fs::File::open(path.parent().unwrap())?.sync_all()?;
        }
        Ok(())
    })?;
    if !single && claimed.try_exists()? {
        remove_empty(&claimed)?;
    }
    for dir in [&retired, &stage] {
        if dir.try_exists()? {
            fs::remove_dir(dir)?;
        }
    }
    recorded["imported"] = json!(true);
    save(&receipt, &recorded)?;
    status(c, h, "sync-imported")?;
    eprintln!("transfer {h} confirmed import and retired staging links");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_never_replaces_an_existing_release() {
        let dir = env::temp_dir().join(format!("media-library-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let from = dir.join("new");
        let to = dir.join("old");
        fs::write(&from, "new").unwrap();
        fs::write(&to, "old").unwrap();
        assert!(publish(&from, &to).is_err());
        assert_eq!(fs::read(&to).unwrap(), b"old");
        fs::remove_file(&to).unwrap();
        publish(&from, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"new");
        fs::remove_file(to).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn reject_escapes_and_partial() {
        for n in ["", "/absolute", "a/../b", ".hidden", "a//b", "a/./b"] {
            assert!(!safe(n));
        }
        assert!(
            manifest(&json!([{"index":0,"size":1,"name":"test","progress":1,"priority":0}]))
                .is_err()
        );
    }
}
