use super::*;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Component;

// Traverse relative to pinned directory descriptors. Never follow a symlink,
// even if a download is moved while it is being copied.
fn source(root: &File, path: &Path) -> Result<File> {
    let mut current = root.try_clone()?;
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err("unsafe torrent path".into());
        };
        let name = CString::new(name.as_bytes())?;
        // SAFETY: the parent descriptor and nul-terminated name are live.
        let fd = unsafe {
            libc::openat(
                current.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: openat returned a new owned descriptor.
        current = unsafe { File::from_raw_fd(fd) };
    }
    if !current.metadata()?.is_file() {
        return Err("expected regular download".into());
    }
    Ok(current)
}

fn commit(stage: &Path, dest: &Path) -> io::Result<()> {
    let a = CString::new(stage.as_os_str().as_bytes())?;
    let b = CString::new(dest.as_os_str().as_bytes())?;
    // SAFETY: both names are live C strings. Never replace an existing entry.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn copy_files(root: &File, media: &Path, hash: &str, files: &[Value]) -> Result {
    if files.is_empty() {
        return Err("empty torrent".into());
    }
    let dest = media.join("library").join(hash);
    let stage = media.join(".qb-incoming").join(hash);
    if dest.try_exists()? {
        // Retry after a crash between publication and tagging.
        if fs::read_to_string(dest.join(".qb-published"))? == hash {
            return Ok(());
        }
        return Err("publication collision".into());
    }
    // Only one systemd job runs at a time. Interrupted copies stay private.
    if stage.try_exists()? {
        fs::remove_dir_all(&stage)?;
    }
    fs::create_dir(&stage)?;
    let result = (|| -> Result {
        for file in files {
            let path = Path::new(file["name"].as_str().ok_or("missing file name")?);
            let size = file["size"].as_u64().ok_or("missing file size")?;
            if file["progress"].as_f64() != Some(1.0) && size != 0 {
                return Err("incomplete torrent".into());
            }
            let mut input = source(root, path)?;
            let before = input.metadata()?;
            if before.len() != size {
                return Err("size mismatch".into());
            }
            let target = stage.join(path);
            let parent = target.parent().ok_or("invalid destination")?;
            fs::create_dir_all(parent)?;
            let mut output = File::create_new(&target)?;
            if io::copy(&mut input, &mut output)? != size
                || before.modified()? != input.metadata()?.modified()?
            {
                return Err("file changed during copy".into());
            }
            output.sync_all()?;
            File::open(parent)?.sync_all()?;
        }
        let mut marker = File::create_new(stage.join(".qb-published"))?;
        marker.write_all(hash.as_bytes())?;
        marker.sync_all()?;
        File::open(&stage)?.sync_all()?;
        commit(&stage, &dest)?;
        File::open(media.join("library"))?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}

fn list(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "expected an array".into())
}

pub fn run() -> Result {
    let root = File::open(DOWNLOADS)?;
    let media = Path::new("/data");
    for dir in ["library", ".qb-incoming"] {
        if !fs::symlink_metadata(media.join(dir))?.is_dir() {
            return Err("missing publisher directory".into());
        }
    }
    let mut failed = false;
    for torrent in list(&api("torrents/info?filter=completed", None)?)? {
        let hash = torrent["hash"].as_str().ok_or("missing hash")?;
        if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid torrent hash".into());
        }
        let tags = torrent["tags"]
            .as_str()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .collect::<Vec<_>>();
        if tags.contains(&"media-copied")
            || !matches!(
                torrent["state"].as_str(),
                Some("uploading" | "stalledUP" | "forcedUP" | "queuedUP" | "stoppedUP")
            )
        {
            continue;
        }
        let copy = (|| -> Result {
            if torrent["save_path"].as_str().map(Path::new) != Some(Path::new(DOWNLOADS)) {
                return Err("unsupported save path".into());
            }
            let files = api(&format!("torrents/files?hash={hash}"), None)?;
            copy_files(&root, media, hash, list(&files)?)
        })();
        let tag = match copy {
            Ok(()) => {
                if tags.contains(&"media-error") {
                    api(
                        "torrents/removeTags",
                        Some(&format!("hashes={hash}&tags=media-error")),
                    )?;
                }
                "media-copied"
            }
            Err(err) => {
                eprintln!("{hash}: {err}");
                failed = true;
                "media-error"
            }
        };
        if !tags.contains(&tag) {
            api(
                "torrents/addTags",
                Some(&format!("hashes={hash}&tags={tag}")),
            )?;
        }
    }
    if failed {
        return Err("one or more copies failed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn publication_is_atomic_confined_and_repeatable() -> Result {
        let tmp = std::env::temp_dir().join(format!("qb-test-{}", std::process::id()));
        fs::create_dir(&tmp)?;
        for d in ["library", ".qb-incoming", "src"] {
            fs::create_dir(tmp.join(d))?;
        }
        let root = File::open(tmp.join("src"))?;
        fs::write(tmp.join("src/test"), "abc")?;
        std::os::unix::fs::symlink("../", tmp.join("src/link"))?;
        let file = json!({"name":"test","progress":1,"size":3});
        for name in ["../test", "/etc/passwd", "link/src/test", "missing"] {
            let bad = json!({"name":name,"progress":1,"size":3});
            assert!(copy_files(&root, &tmp, "hash", &[file.clone(), bad]).is_err());
            assert!(!tmp.join("library/hash").exists());
        }
        copy_files(&root, &tmp, "hash", std::slice::from_ref(&file))?;
        fs::remove_file(tmp.join("src/test"))?;
        copy_files(&root, &tmp, "hash", &[file])?;
        assert_eq!(fs::read(tmp.join("library/hash/test"))?, b"abc");
        fs::create_dir(tmp.join("other"))?;
        assert!(commit(&tmp.join("other"), &tmp.join("library/hash")).is_err());
        fs::remove_dir_all(tmp)?;
        Ok(())
    }
}
