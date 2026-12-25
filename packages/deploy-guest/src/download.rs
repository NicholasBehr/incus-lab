//! Only idempotent GitHub reads may retry. Publication still verifies the
//! workflow, source commit, checksums and embedded revision on every attempt.
use super::*;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::process::ChildStdout;

const CACHE: &str = "/var/cache/incus-backup/deploy-artifacts";
const BUDGET: u64 = 8 << 30;
pub(super) const RESERVE: u64 = 2 << 30;

fn transient(exit: Option<i32>, stderr: &[u8]) -> bool {
    if exit == Some(124) {
        return true; // coreutils timeout
    }
    let message = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    exit == Some(1)
        && [
            "http 502",
            "http 503",
            "http 504",
            "unexpected eof",
            "connection reset by peer",
            "i/o timeout",
            "temporary failure in name resolution",
        ]
        .iter()
        .any(|s| message.contains(s))
}

fn get<T: Send>(
    config: &Config,
    endpoint: &str,
    mut read: impl FnMut(ChildStdout) -> Result<T> + Send,
) -> Result<T> {
    for attempt in 1..=3 {
        // The unprivileged client gets only pipes, never a writable descriptor
        // for the archive later consumed as root.
        sync::check()?;
        let mut child = as_user(config, "timeout")?
            .args([
                "--foreground",
                "--kill-after=5s",
                if endpoint.ends_with("/zip") || endpoint.starts_with("releases/assets/") {
                    "1h"
                } else {
                    "90s"
                },
                "gh",
                "api",
                "--hostname",
                "github.com",
            ])
            .args(if endpoint.starts_with("releases/assets/") {
                &["-H", "Accept: application/octet-stream"][..]
            } else {
                &[]
            })
            .arg(format!("repos/{}/{endpoint}", config.repository))
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut errors = child.stderr.take().ok_or("missing gh diagnostics")?;
        let stdout = child.stdout.take().ok_or("missing gh body")?;
        let (status, body, diagnostic) = std::thread::scope(|scope| -> Result<_> {
            let reader = scope.spawn(move || -> io::Result<_> {
                let mut buf = Vec::new();
                errors.by_ref().take(8192).read_to_end(&mut buf)?;
                io::copy(&mut errors, &mut io::sink())?;
                Ok(buf)
            });
            let reader_body = scope.spawn(|| read(stdout).map_err(|e| e.to_string()));
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if sync::check().is_err() {
                    // We own this unreaped child and its isolated process group.
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                    break child.wait()?;
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            let body = reader_body
                .join()
                .map_err(|_| "transfer interrupted")?
                .map_err(|e| -> Box<dyn std::error::Error> { e.into() });
            Ok((
                status,
                body,
                reader.join().map_err(|_| "gh diagnostics interrupted")??,
            ))
        })?;
        sync::check()?;
        let body = body?;
        if status.success() {
            return Ok(body);
        }
        if !transient(status.code(), &diagnostic) || attempt == 3 {
            // GitHub errors can include signed URLs and credentials.
            return Err(format!(
                "GitHub GET {endpoint} failed ({status}). Inspect Actions access and connectivity."
            )
            .into());
        }
        let delay = 1 << (attempt - 1);
        progress(&format!(
            "GitHub transfer interrupted. Retry {}/3 in {delay}s",
            attempt + 1
        ));
        std::thread::sleep(Duration::from_secs(delay));
    }
    unreachable!()
}

pub(super) fn metadata(config: &Config, endpoint: &str) -> Result<Value> {
    let bytes = get(config, endpoint, |body| {
        let mut bytes = Vec::new();
        body.take((8 << 20) + 1).read_to_end(&mut bytes)?;
        require(bytes.len() <= 8 << 20, "oversized GitHub response")?;
        Ok(bytes)
    })?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn stream(
    mut body: ChildStdout,
    file: &mut File,
    row: &sync::Row,
    limit: u64,
    offset: u64,
) -> Result<u64> {
    let interval = Duration::from_secs(if row.terminal { 1 } else { 30 });
    let start = Instant::now();
    let mut last = start;
    let mut bytes = 0;
    let mut previous = 0;
    let mut block = vec![0; 256 * 1024];
    loop {
        let n = body.read(&mut block)?;
        bytes += n as u64;
        require(
            bytes <= limit,
            "artifact exceeds advertised size or staging capacity",
        )?;
        file.write_all(&block[..n])?;
        if n == 0 || last.elapsed() >= interval {
            let (from, elapsed) = if n == 0 {
                (0, start.elapsed())
            } else {
                (previous, last.elapsed())
            };
            let rate = (bytes - from) as f64 / elapsed.as_secs_f64().max(0.001) / 1e6;
            row.transfer(offset + bytes, rate);
            last = Instant::now();
            previous = bytes;
        }
        if n == 0 {
            return Ok(bytes);
        }
    }
}

fn private(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let meta = dir.symlink_metadata()?;
    require(
        meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o077 == 0,
        "artifact cache must be a private root-owned directory",
    )
}

// Reserve space before opening the download. Only our content-addressed files
// are eviction candidates. No cache file is a source of trust.
fn reserve(dir: &Path, incoming: u64, free: u64, budget: u64) -> Result<bool> {
    let mut entries = Vec::new();
    let mut used = 0u64;
    for item in dir.read_dir()? {
        let path = item?.path();
        if path.extension().is_none_or(|ext| ext != "zip")
            || !path
                .file_stem()
                .and_then(|v| v.to_str())
                .is_some_and(|v| hex(v, &[64]))
        {
            continue;
        }
        let meta = path.symlink_metadata()?;
        require(
            meta.is_file() && meta.nlink() == 1,
            "unexpected link in artifact cache",
        )?;
        used = used.checked_add(meta.len()).ok_or("cache size overflow")?;
        entries.push((meta.modified()?, path, meta.len()));
    }
    entries.sort();
    let mut free = free;
    for (_, path, len) in entries {
        if used <= budget - incoming && free >= incoming + RESERVE {
            break;
        }
        fs::remove_file(&path)?;
        used -= len;
        free = free.saturating_add(len);
    }
    Ok(free >= incoming + RESERVE)
}

pub(super) fn available(dir: &Path) -> Result<u64> {
    let out = String::from_utf8(output(cmd("df").args(["-B1", "--output=avail"]).arg(dir))?)?;
    Ok(out
        .lines()
        .nth(1)
        .ok_or("unknown artifact cache space")?
        .trim()
        .parse()?)
}

// One cache owner across processes. Within a batch workers only read the
// cache. Eviction and installation run after every reader has joined.
pub(super) fn session() -> Result<File> {
    let dir = Path::new(CACHE);
    private(dir.parent().unwrap())?;
    private(dir)?;
    let lock = File::open(dir)?;
    lock.try_lock()
        .map_err(|_| "another image sync or import owns the artifact cache")?;
    let partial = dir.join("incoming");
    if partial.try_exists()? {
        fs::remove_file(partial)?;
    }
    Ok(lock)
}

fn cached(release: &Release) -> PathBuf {
    Path::new(CACHE).join(format!("{}.zip", release.digest))
}

pub(super) fn hit(release: &Release) -> Result<Option<PathBuf>> {
    let target = cached(release);
    if let Ok(meta) = target.symlink_metadata() {
        require(
            meta.is_file() && meta.nlink() == 1,
            "unexpected link in artifact cache",
        )?;
        if Some(meta.len()) == release.size && sha256(&target)? == release.digest {
            return Ok(Some(target));
        }
        progress("Cached artifact failed validation. Fetching a fresh copy.");
    }
    Ok(None)
}

pub(super) fn save(release: &Release, temp: &Temp) -> Result<()> {
    let zip = temp.0.join("artifact.zip");
    if !zip.try_exists()? {
        return Ok(());
    }
    let dir = Path::new(CACHE);
    let bytes = zip.metadata()?.len();
    if bytes <= BUDGET
        && reserve(dir, bytes, available(dir)?, BUDGET)?
        && available(dir)? >= bytes + RESERVE
    {
        let target = cached(release);
        if let Err(err) = fs::rename(&zip, &target) {
            if err.raw_os_error() != Some(libc::EXDEV) {
                return Err(err.into());
            }
            let partial = dir.join("incoming");
            fs::copy(&zip, &partial)?;
            fs::rename(partial, &target)?;
            fs::remove_file(zip)?;
        }
        File::open(target)?.sync_all()?;
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

pub(super) fn artifact(
    config: &Config,
    release: &Release,
    temp: &Temp,
    limit: u64,
    row: &sync::Row,
) -> Result<PathBuf> {
    let zip = temp.0.join("artifact.zip");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .mode(0o600)
        .create_new(true)
        .open(&zip)?;
    let mut length = 0;
    let mut append = |endpoint: String, size: u64| -> Result<()> {
        require(size <= limit - length, "asset exceeds release size")?;
        let n = get(config, &endpoint, |body| {
            use std::io::{Seek, SeekFrom};
            file.set_len(length)?;
            file.seek(SeekFrom::Start(length))?;
            stream(body, &mut file, row, size, length)
        })?;
        require(
            release.size.is_none() || n == size,
            "incomplete release part",
        )?;
        length += n;
        Ok(())
    };
    if release.assets.is_empty() {
        append(format!("actions/artifacts/{}/zip", release.id), limit)?;
    } else {
        for (id, size) in &release.assets {
            append(format!("releases/assets/{id}"), *size)?;
        }
    }
    require(
        release.size.is_none_or(|s| s == length),
        "incomplete artifact download",
    )?;
    Ok(zip)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_only_read_transport_failures() {
        assert!(transient(Some(124), b""));
        assert!(transient(Some(1), b"HTTP 503"));
        assert!(transient(Some(1), b"unexpected EOF"));
        for err in [
            "HTTP 401",
            "HTTP 403",
            "HTTP 404",
            "unrecognized command",
            "",
        ] {
            assert!(!transient(Some(1), err.as_bytes()));
        }
        assert!(!transient(None, b"HTTP 502"));
    }

    #[test]
    fn eviction_respects_budget_and_free_space_without_following_links() -> Result<()> {
        let dir = Temp(std::env::temp_dir().join(format!(
            "cache-test-{}-{}",
            std::process::id(),
            stamp()?
        )));
        fs::create_dir(&dir.0)?;
        let cache = dir.0.join(format!("{}.zip", "a".repeat(64)));
        let other = dir.0.join("other.zip");
        fs::write(&cache, b"sample")?;
        fs::write(&other, b"keep")?;
        assert!(reserve(&dir.0, 2, RESERVE + 2, 8)?);
        assert!(cache.exists());
        assert!(reserve(&dir.0, 3, RESERVE + 3, 8)?);
        assert!(!cache.exists());
        fs::write(&cache, b"sample")?;
        assert!(!reserve(&dir.0, 2, 0, 8)?);
        assert!(!cache.exists());
        std::os::unix::fs::symlink(&other, &cache)?;
        assert!(reserve(&dir.0, 2, 0, 8).is_err());
        assert_eq!(fs::read(&other)?, b"keep");
        Ok(())
    }
}
