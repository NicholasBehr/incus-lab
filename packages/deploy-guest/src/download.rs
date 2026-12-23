//! Only idempotent GitHub reads may retry. Publication still verifies the
//! workflow, source commit, checksums and embedded revision on every attempt.
use super::*;
use std::io::{self, IsTerminal, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::process::ChildStdout;

const CACHE: &str = "/var/cache/incus-backup/deploy-artifacts";
const BUDGET: u64 = 8 << 30;
const RESERVE: u64 = 2 << 30;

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

fn get<T>(
    config: &Config,
    endpoint: &str,
    mut read: impl FnMut(ChildStdout) -> Result<T>,
) -> Result<T> {
    for attempt in 1..=3 {
        // The unprivileged client gets only pipes, never a writable descriptor
        // for the archive later consumed as root.
        let mut child = as_user(config, "timeout")?
            .args([
                "--foreground",
                "--kill-after=5s",
                if endpoint.ends_with("/zip") {
                    "1h"
                } else {
                    "90s"
                },
                "gh",
                "api",
                "--hostname",
                "github.com",
                &format!("repos/{}/{endpoint}", config.repository),
            ])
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
            let body = read(stdout);
            let status = child.wait()?;
            Ok((
                status,
                body,
                reader.join().map_err(|_| "gh diagnostics interrupted")??,
            ))
        })?;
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
    id: u64,
    size: Option<u64>,
    limit: u64,
) -> Result<u64> {
    let terminal = io::stderr().is_terminal();
    let interval = Duration::from_secs(if terminal { 1 } else { 30 });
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
            let total = size.map_or(String::new(), |s| format!(" / {:.1}", s as f64 / 1e6));
            let line = format!(
                "Artifact {id}  {:.1}{total} MB  {rate:.1} MB/s  {:.0}s",
                bytes as f64 / 1e6,
                start.elapsed().as_secs_f64()
            );
            if terminal {
                eprint!("\r{line}\x1b[K");
                if n == 0 {
                    eprintln!()
                }
            } else {
                progress(&line)
            }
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

pub(super) struct Archive {
    pub path: PathBuf,
    // Remain locked through extraction, never through Incus publication.
    _lock: Option<File>,
}

pub(super) fn artifact(
    config: &Config,
    id: u64,
    digest: &str,
    size: Option<u64>,
    temp: &Path,
) -> Result<Archive> {
    require(hex(digest, &[64]), "invalid GitHub artifact digest")?;
    let dir = Path::new(CACHE);
    let target = dir.join(format!("{digest}.zip"));
    let mut lock = None;
    let mut zip = temp.join("artifact.zip");
    if let Some(bytes) = size.filter(|n| (1..=BUDGET).contains(n)) {
        private(dir.parent().unwrap())?;
        private(dir)?;
        let guard = File::open(dir)?;
        guard.lock()?;
        let partial = dir.join("incoming");
        if partial.try_exists()? {
            fs::remove_file(&partial)?;
        }
        if let Ok(meta) = target.symlink_metadata() {
            require(
                meta.is_file() && meta.nlink() == 1,
                "unexpected link in artifact cache",
            )?;
            if meta.len() == bytes && sha256(&target)? == digest {
                progress(&format!("Reused verified artifact {id} from cache"));
                return Ok(Archive {
                    path: target,
                    _lock: Some(guard),
                });
            }
            progress("Cached artifact failed validation. Fetching a fresh copy.");
            fs::remove_file(&target)?;
        }
        if reserve(dir, bytes, available(dir)?, BUDGET)? && available(dir)? >= bytes + RESERVE {
            lock = Some(guard);
            zip = partial;
        }
    }
    let limit = if lock.is_some() {
        size.ok_or("missing cache size")?
    } else {
        let free = available(temp)?.saturating_sub(RESERVE);
        let limit = size.unwrap_or(free);
        require(
            limit > 0 && limit <= free,
            "insufficient artifact staging space",
        )?;
        limit
    };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .mode(0o600)
        .create_new(true)
        .open(&zip)?;
    let result = timed(&format!("downloading artifact {id}"), || {
        get(config, &format!("actions/artifacts/{id}/zip"), |body| {
            use std::io::Seek;
            file.set_len(0)?;
            file.rewind()?;
            stream(body, &mut file, id, size, limit)
        })
    })
    .and_then(|length| {
        require(
            size.is_none_or(|s| s == length),
            "incomplete artifact download",
        )?;
        progress(&format!("verifying artifact digest sha256:{digest}"));
        require(
            sha256(&zip)? == digest,
            "download differs from GitHub artifact digest",
        )
    });
    if let Err(e) = result {
        fs::remove_file(&zip)?;
        return Err(e);
    }
    if let Some(dir) = &lock {
        file.sync_all()?;
        fs::rename(&zip, &target)?;
        dir.sync_all()?;
        zip = target;
    }
    Ok(Archive {
        path: zip,
        _lock: lock,
    })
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
