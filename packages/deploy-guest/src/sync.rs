//! Parallelize untrusted preparation only. No worker can inherit the publication lock.
use super::*;
use releases::{catalog_lock, inventory, release, retained, JOURNALS};
use std::io::IsTerminal;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

const DOWNLOADS: usize = 4;
const VERIFIERS: usize = 2;
use download::RESERVE;
static CANCEL: AtomicBool = AtomicBool::new(false);

extern "C" fn cancel(_: libc::c_int) {
    CANCEL.store(true, Ordering::Relaxed);
}
pub(super) fn signals() -> Result<()> {
    // No SA_RESTART: a signal must also wake the main thread if it is
    // waiting for the lifecycle flock. The handler only sets an atomic flag.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = cancel as *const () as libc::sighandler_t;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: action and the function pointer remain valid through this call.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}
pub(super) fn check() -> Result<()> {
    require(!CANCEL.load(Ordering::Relaxed), "image sync cancelled")
}

pub(super) fn run(config: &Config) -> Result<()> {
    signals()?;
    drop(catalog_lock(Path::new(JOURNALS))?);
    let images = inventory("prod")?;
    let mut runs = BTreeMap::new();
    let mut selected = BTreeSet::new();
    let mut plan = Vec::new();
    let mut page = 1;
    loop {
        let response = download::metadata(
            config,
            &format!("actions/artifacts?per_page=100&page={page}"),
        )?;
        let artifacts = response["artifacts"]
            .as_array()
            .ok_or("missing artifacts")?;
        for artifact in artifacts {
            let run = &artifact["workflow_run"];
            if artifact["expired"] != false || run["head_branch"] != "main" {
                continue;
            }
            let revision = run["head_sha"].as_str().unwrap_or_default();
            let Ok((kind, number)) =
                release(artifact["name"].as_str().unwrap_or_default(), revision)
            else {
                continue;
            };
            let id = artifact["id"]
                .as_u64()
                .ok_or("invalid artifact ID")?
                .to_string();
            if images.iter().any(|image| {
                let p = &image["properties"];
                p["user.service.repository"] == config.repository
                    && p["user.service.kind"] == kind
                    && p["user.service.version"] == number
                    && p["user.service.revision"] == revision
                    && p[format!("user.service.artifact-{id}")] == "verified"
                    && p["user.service.attested"] == revision
                    && retained(image).is_ok()
            }) {
                continue;
            }
            let run_id = run["id"].as_u64().ok_or("invalid run ID")?;
            if let std::collections::btree_map::Entry::Vacant(slot) = runs.entry(run_id) {
                let info = download::metadata(config, &format!("actions/runs/{run_id}"))?;
                // Only CI pushes qualify. Cache rejected runs too.
                slot.insert(if info["event"] == "push" && run_revision(&info).is_ok() {
                    Some(load_run(config, run_id, &info)?)
                } else {
                    None
                });
            }
            let Some(source) = &runs[&run_id] else {
                continue;
            };
            require(
                source.revision == revision,
                "run revision changed during discovery",
            )?;
            let release = source.select(run_id, Some(kind))?;
            require(
                release.id.to_string() == id && release.version == number,
                "artifact changed during discovery",
            )?;
            if selected.insert(release.id) {
                plan.push(release);
            }
        }
        if artifacts.len() < 100 {
            break;
        }
        page += 1;
    }
    process(config, "prod", &plan)
}

#[derive(Default)]
struct State {
    phase: &'static str,
    bytes: u64,
    rate: f64,
    done: Option<Duration>,
    cached: bool,
}
pub(super) struct Row<'a> {
    release: &'a Release,
    pub terminal: bool,
    start: Instant,
    state: Mutex<State>,
}
impl Row<'_> {
    fn phase(&self, phase: &'static str) {
        let mut state = self.state.lock().unwrap();
        state.phase = phase;
        state.cached |= phase == "Cached";
        if matches!(phase, "Ready" | "Failed") {
            state.done = Some(self.start.elapsed());
        }
        if !self.terminal {
            progress(&format!(
                "{} {}  {phase}",
                self.release.kind, self.release.version
            ));
        }
    }
    pub fn transfer(&self, bytes: u64, rate: f64) {
        let mut state = self.state.lock().unwrap();
        state.bytes = bytes;
        state.rate = rate;
        if !self.terminal {
            progress(&format!(
                "{}  {:.1} MB  {rate:.1} MB/s  {:.0}s",
                self.release.kind,
                bytes as f64 / 1e6,
                self.start.elapsed().as_secs_f64()
            ));
        }
    }
    fn line(&self) -> String {
        let s = self.state.lock().unwrap();
        let total = self
            .release
            .size
            .map_or("?".into(), |n| format!("{:.1}", n as f64 / 1e6));
        let received = if s.cached {
            "cache".into()
        } else {
            format!("{:.1}/{total}", s.bytes as f64 / 1e6)
        };
        format!(
            "{:<17} {:<10} {:<12} {:>16} {:>7.1} {:>6.1}s",
            self.release.kind,
            self.release.version,
            s.phase,
            received,
            s.rate,
            s.done.unwrap_or_else(|| self.start.elapsed()).as_secs_f64()
        )
    }
}

fn render(rows: &[Row], redraw: bool) {
    let mut screen = if redraw {
        format!("\x1b[{}A", rows.len() + 1)
    } else {
        String::new()
    };
    screen.push_str(
        "SERVICE           VERSION    PHASE             RECEIVED MB    MB/s ELAPSED\x1b[K\n",
    );
    for row in rows {
        screen.push_str(&format!("{}\x1b[K\n", row.line()));
    }
    eprint!("{screen}");
}

// GitHub wraps already compressed root images. Bound actual expansion too,
// including a small allowance for release metadata and ZIP compression.
fn staging(size: u64) -> Result<u64> {
    require(size > 0, "empty artifact")?;
    size.checked_mul(2)
        .and_then(|n| n.checked_add(16 << 20))
        .ok_or_else(|| "artifact size overflow".into())
}
fn batch(plan: &[Release], free: u64) -> Result<Vec<u64>> {
    let mut remaining = free.saturating_sub(RESERVE);
    let mut limits = Vec::new();
    for release in plan.iter().take(DOWNLOADS) {
        let size = release
            .size
            .unwrap_or(remaining.saturating_sub(16 << 20) / 2);
        let Some(left) = remaining.checked_sub(staging(size)?) else {
            break;
        };
        limits.push(size);
        remaining = left;
        if release.size.is_none() {
            break;
        }
    }
    require(
        !limits.is_empty(),
        "insufficient staging space for download and extraction with 2 GiB reserve",
    )?;
    Ok(limits)
}

struct Ready {
    temp: Temp,
    image: PreparedImport,
}
fn prepare(config: &Config, row: &Row, limit: u64, slot: &Mutex<()>) -> Result<Ready> {
    let r = row.release;
    let temp = Temp::new()?;
    check()?;
    row.phase("Checking");
    release_contract(config, &r.kind, &r.revision, &r.version)?;
    let hit = {
        let _permit = slot.lock().unwrap();
        download::hit(r)?
    };
    let zip = if let Some(path) = hit {
        if !row.terminal {
            progress(&format!("Reused verified artifact {} from cache", r.id));
        }
        row.phase("Cached");
        path
    } else {
        row.phase("Downloading");
        download::artifact(config, r, &temp, limit, row)?
    };
    row.phase("Waiting");
    let _permit = slot.lock().unwrap();
    check()?;
    row.phase("Verifying");
    if zip.starts_with(&temp.0) {
        require(
            sha256(&zip)? == r.digest,
            "download differs from GitHub artifact digest",
        )?;
    }
    let image = verify(config, r, &temp, &zip, staging(limit)? - limit)?;
    Ok(Ready { temp, image })
}

fn wave(config: &Config, rows: &[Row], limits: &[u64]) -> Result<Vec<Ready>> {
    let slots = [const { Mutex::new(()) }; VERIFIERS];
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let slot = &slots[i % VERIFIERS];
            workers.push(scope.spawn(move || {
                let result = prepare(config, row, limits[i], slot);
                row.phase(if result.is_ok() { "Ready" } else { "Failed" });
                result.map_err(|e| {
                    format!(
                        "sync stopped at {} {} (run {}): {e}",
                        row.release.kind, row.release.version, row.release.run_id
                    )
                })
            }));
        }
        if rows[0].terminal {
            render(rows, false);
            while workers.iter().any(|w| !w.is_finished()) {
                std::thread::sleep(Duration::from_millis(300));
                render(rows, true);
            }
        }
        let mut ready = Vec::new();
        let mut errors = Vec::new();
        for (row, worker) in rows.iter().zip(workers) {
            match worker.join() {
                Ok(Ok(item)) => ready.push((row.release, item)),
                Ok(Err(e)) => errors.push(e),
                Err(_) => errors.push("sync worker panicked".into()),
            }
        }
        check()?;
        for (release, item) in &ready {
            check()?;
            download::save(release, &item.temp)?;
        }
        require(errors.is_empty(), &errors.join("\n"))?;
        Ok(ready.into_iter().map(|(_, item)| item).collect())
    })
}

pub(super) fn process(config: &Config, project: &str, plan: &[Release]) -> Result<()> {
    if plan.is_empty() {
        return Ok(());
    }
    let _cache = download::session()?;
    let start = Instant::now();
    let mut fetched = BTreeSet::new();
    let mut finished = 0;
    let mut received = 0u64;
    let terminal = std::io::stderr().is_terminal();
    let result = (|| -> Result<()> {
        while finished < plan.len() {
            check()?;
            let pending = &plan[finished..];
            let limits = batch(pending, download::available(Path::new("/var/tmp"))?)?;
            let batch = &pending[..limits.len()];
            for r in batch {
                check()?;
                if fetched.insert(&r.revision) {
                    fetch_revision(config, &r.revision)?;
                }
            }
            let rows: Vec<_> = batch
                .iter()
                .map(|release| Row {
                    release,
                    terminal,
                    start: Instant::now(),
                    state: Mutex::default(),
                })
                .collect();
            let ready = wave(config, &rows, &limits);
            for row in &rows {
                received += row.state.lock().unwrap().bytes;
            }
            for (r, item) in batch.iter().zip(ready?) {
                check()?;
                progress(&format!(
                    "Publishing {} {} ({}/{})",
                    r.kind,
                    r.version,
                    finished + 1,
                    plan.len()
                ));
                releases::commit(config, project, item.image).map_err(|e| {
                    format!(
                        "sync stopped at {} {} (run {}): {e}",
                        r.kind, r.version, r.run_id
                    )
                })?;
                finished += 1;
            }
        }
        Ok(())
    })();
    eprintln!(
        "Images published {finished}/{}   Received {:.1} MB   Elapsed {:.1}s",
        plan.len(),
        received as f64 / 1e6,
        start.elapsed().as_secs_f64()
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(size: Option<u64>) -> Release {
        Release {
            run_id: 42,
            revision: "a".repeat(40),
            id: 1,
            kind: "demo".into(),
            version: "1.0.0".into(),
            digest: "b".repeat(64),
            size,
        }
    }
    #[test]
    fn limits_concurrent_downloads_and_accounts_for_unpacked_files() {
        let plan: Vec<_> = (0..6).map(|_| fixture(Some(1 << 30))).collect();
        let one = staging(1 << 30).unwrap();
        assert_eq!(batch(&plan, RESERVE + 6 * one).unwrap().len(), 4);
        assert_eq!(batch(&plan, RESERVE + 3 * one - 1).unwrap().len(), 2);
        assert!(batch(&plan, RESERVE + one - 1).is_err());
        assert!(staging(u64::MAX).is_err());
        assert!(staging(0).is_err());
        assert_eq!(
            batch(&[fixture(None), fixture(Some(1))], RESERVE + one).unwrap(),
            [1 << 30]
        );
    }
    #[test]
    fn refuses_ambiguous_or_wrong_artifacts() {
        let mut run = Run {
            revision: "a".repeat(40),
            items: vec![
                json!({"id":1,"name":"demo-1.0.0-aaaaaaaa-attested","expired":false,"digest":format!("sha256:{}","b".repeat(64))}),
            ],
        };
        assert_eq!(run.select(42, Some("demo")).unwrap().id, 1);
        assert!(run.select(42, Some("other")).is_err());
        run.items.push(run.items[0].clone());
        assert!(run.select(42, Some("demo")).is_err());
    }
}
