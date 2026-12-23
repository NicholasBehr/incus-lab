//! Public counters and phase names only. Never pass arbitrary subprocess output.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, Debug)]
pub enum Event {
    Queued,
    Phase(String),
    ImageCached,
    Completed,
    Failed,
    Capture(String),
    Timing(String, u64),
}
#[derive(Serialize, Deserialize, Debug)]
pub struct Record {
    pub service: String,
    pub time: u64,
    pub event: Event,
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn valid_job(dir: &Path) -> bool {
    dir.parent() == Some(Path::new(LIVE))
        && dir
            .file_name()
            .and_then(|id| id.to_str())
            .is_some_and(valid_id)
}
fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|c| c.is_ascii_hexdigit())
}
pub fn emit(service: &str, event: Event) {
    let Some(dir) = std::env::var_os("BACKUP_PROGRESS_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    if service.is_empty() || !valid_job(dir) {
        return;
    }
    let record = Record {
        service: service.to_owned(),
        time: now(),
        event,
    };
    if let Ok(mut line) = serde_json::to_vec(&record) {
        line.push(b'\n');
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut file) = fs::OpenOptions::new()
            .custom_flags(libc::O_NOFOLLOW)
            .append(true)
            .create(true)
            .mode(0o600)
            .open(dir.join("events"))
        {
            // One O_APPEND write per event across all worker processes.
            let _ = file.write(&line);
        }
    }
}

use std::collections::BTreeMap;
pub const LIVE: &str = "/run/backup-jobs";
pub const HISTORY: &str = "/var/lib/incus-backup/job-history";

#[derive(Default, Deserialize, Serialize, Clone, Debug)]
#[serde(default)]
pub struct Transfer {
    pub service: String,
    pub phase: String,
    pub uploaded: u64,
    pub downloaded: u64,
    pub upload_bps: u64,
    pub download_bps: u64,
    pub processed: u64,
    pub hashed: u64,
    pub reused: u64,
    pub remote_reused: u64,
    pub remote_read: u64,
    pub updated_ms: u64,
    pub idle_ms: u64,
    pub finished: bool,
    pub elapsed_ms: u64,
    pub done: Option<u64>,
    pub total: Option<u64>,
    pub unit: Option<String>,
}
#[derive(Default, Deserialize, Serialize, Clone, Debug)]
pub struct Row {
    pub phase: String,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub image_cached: bool,
    pub archive: Option<String>,
    pub timings_ms: BTreeMap<String, u64>,
    pub uploaded: u64,
    pub downloaded: u64,
    pub processed: u64,
    pub hashed: u64,
    pub reused: u64,
    pub remote_reused: u64,
    pub remote_read: u64,
    #[serde(default)]
    pub transfer_ms: u64,
    pub active: Option<Transfer>,
}
pub type Rows = BTreeMap<String, Row>;
impl Row {
    fn update(&mut self, r: Record) {
        match r.event {
            Event::Queued => self.phase = "Queued".into(),
            Event::Phase(p) => {
                self.phase = p;
                self.ended_ms = None;
            }
            Event::ImageCached => self.image_cached = true,
            Event::Capture(a) => self.archive = Some(a),
            Event::Timing(p, ms) => {
                self.timings_ms.insert(p, ms);
            }
            Event::Completed | Event::Failed => {
                self.phase = if matches!(r.event, Event::Completed) {
                    "Completed"
                } else {
                    "Failed"
                }
                .into();
                self.ended_ms = Some(r.time);
            }
        }
        if self.started_ms == 0 && self.phase != "Queued" {
            self.started_ms = r.time
        }
    }
    fn add(&mut self, t: Transfer) {
        self.transfer_ms += t.elapsed_ms;
        self.uploaded += t.uploaded;
        self.downloaded += t.downloaded;
        self.hashed += t.hashed;
        self.reused += t.reused;
        self.remote_reused += t.remote_reused;
        self.remote_read += t.remote_read;
        if t.phase == "upload data" {
            self.processed += t.processed;
        }
        if !t.finished
            && self.ended_ms.is_none()
            && self
                .active
                .as_ref()
                .is_none_or(|old| old.updated_ms < t.updated_ms)
        {
            self.active = Some(t)
        }
    }
    pub fn average_rates(&self) -> Option<String> {
        let rate = |bytes: u64| size(bytes.saturating_mul(1000) / self.transfer_ms);
        (self.transfer_ms > 0 && (self.uploaded > 0 || self.downloaded > 0)).then(|| {
            format!(
                "Borg average   {}/s sent   {}/s received",
                rate(self.uploaded),
                rate(self.downloaded)
            )
        })
    }
    pub fn reuse(&self) -> String {
        let total = self.remote_read + self.remote_reused;
        if total == 0 {
            "—".into()
        } else {
            format!("{:.1}%", 100. * self.remote_reused as f64 / total as f64)
        }
    }
}
pub fn observe(dir: &Path) -> Rows {
    // Deployments have their own events. Include each linked capture once
    // for the live view, but keep the individual archive summaries separate.
    let mut sources = vec![dir.to_owned()];
    if let Ok(ids) = fs::read_to_string(dir.join("captures")) {
        for id in ids.lines().filter(|id| valid_id(id)) {
            sources.push(Path::new(LIVE).join(id));
        }
    }
    let mut records = Vec::new();
    for source in &sources {
        if let Ok(bytes) = fs::read(source.join("events")) {
            records.extend(
                bytes
                    .split(|b| *b == b'\n')
                    .filter_map(|raw| serde_json::from_slice::<Record>(raw).ok()),
            );
        }
    }
    records.sort_by_key(|r| r.time);
    let mut rows = Rows::new();
    for record in records {
        rows.entry(record.service.clone())
            .or_default()
            .update(record);
    }
    for source in sources {
        if let Ok(entries) = fs::read_dir(source) {
            for file in entries.flatten() {
                let name = file.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("borg-") && name.ends_with(".json") {
                    if let Some(t) = fs::read(file.path())
                        .ok()
                        .and_then(|v| serde_json::from_slice::<Transfer>(&v).ok())
                    {
                        if !t.service.is_empty() {
                            rows.entry(t.service.clone()).or_default().add(t);
                        }
                    }
                }
            }
        }
    }
    rows
}

#[derive(Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub command: String,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub state: String,
    pub services: Rows,
}
pub fn saved() -> Vec<Summary> {
    let mut list: Vec<_> = fs::read_dir(HISTORY)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name();
            let id = file.to_str()?;
            if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let entry: Summary = serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
            (entry.id == id).then_some(entry)
        })
        .collect();
    list.sort_by_key(|s| std::cmp::Reverse(s.started_ms));
    list
}

pub fn size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut n = bytes as f64;
    for unit in ["kB", "MB", "GB", "TB", "PB", "EB"] {
        n /= 1000.;
        if n < 1000. {
            return format!("{n:.1} {unit}");
        }
    }
    "—".into()
}
pub fn duration(ms: u64) -> String {
    let sec = ms / 1000;
    if sec < 60 {
        format!("{:.1}s", ms as f64 / 1000.)
    } else if sec < 3600 {
        format!("{}m{:02}s", sec / 60, sec % 60)
    } else {
        format!("{}h{:02}m", sec / 3600, sec / 60 % 60)
    }
}
pub fn local_time(seconds: u64) -> String {
    let Ok(t) = libc::time_t::try_from(seconds) else {
        return "—".into();
    };
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r initializes our caller-owned buffer on success.
    let tm = unsafe {
        if libc::localtime_r(&t, tm.as_mut_ptr()).is_null() {
            return "—".into();
        }
        tm.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

// A summary is an operator convenience. It is never input to recovery or retention.
pub fn persist(summary: &Summary) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let root = Path::new(HISTORY);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    let tmp = root.join(format!(".{}-{}", summary.id, std::process::id()));
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    serde_json::to_writer(&mut out, summary)?;
    out.sync_all()?;
    fs::rename(tmp, root.join(&summary.id))?;
    for old in saved().into_iter().skip(128) {
        let _ = fs::remove_file(root.join(old.id));
    }
    Ok(())
}

pub fn snapshot(path: &Path, state: &str) -> std::io::Result<Summary> {
    let p = path.join("command");
    let stamp = |p: &Path| -> std::io::Result<u64> {
        Ok(p.metadata()?
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64)
    };
    let mut services = observe(path);
    let active = matches!(state, "active" | "activating" | "deactivating");
    if !active {
        for row in services.values_mut() {
            row.active = None;
        }
    }
    Ok(Summary {
        id: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        command: fs::read_to_string(&p)?,
        started_ms: stamp(&p)?,
        finished_ms: if active {
            0
        } else {
            stamp(&path.join("exit")).unwrap_or_else(|_| now())
        },
        state: state.into(),
        services,
    })
}

/// Called during single-threaded startup of a dispatch or rotation worker.
pub fn record_job(command: &str, run: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    use std::{io::Read, os::unix::fs::DirBuilderExt};
    let start = || -> std::io::Result<_> {
        let mut nonce = [0u8; 8];
        fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let path = Path::new(LIVE).join(format!("{:016x}", u64::from_ne_bytes(nonce)));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(LIVE)?;
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let lease = fs::File::create_new(path.join("schedule"))?;
        lease.try_lock()?;
        fs::write(path.join("command"), command)?;
        Ok((path, lease))
    };
    let (path, _lease) = match start() {
        Ok(job) => job,
        Err(e) => {
            eprintln!("Job progress unavailable: {e}");
            return run();
        }
    };
    if let Some(parent) = std::env::var_os("BACKUP_PROGRESS_DIR") {
        let parent = Path::new(&parent);
        if valid_job(parent) {
            use std::os::unix::fs::OpenOptionsExt;
            if let Err(e) = fs::OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(parent.join("captures"))
                .and_then(|mut file| {
                    writeln!(file, "{}", path.file_name().unwrap().to_string_lossy())
                })
            {
                eprintln!("Could not link capture to deployment: {e}");
            }
        }
    }
    std::env::set_var("BACKUP_PROGRESS_DIR", &path);
    let result = run();
    let (code, state) = if result.is_ok() {
        ("0", "completed")
    } else {
        ("1", "failed")
    };
    if let Err(e) = fs::write(path.join("exit"), code)
        .and_then(|_| snapshot(&path, state))
        .and_then(|summary| persist(&summary))
    {
        eprintln!("Job summary unavailable: {e}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cumulative_samples_are_per_process_and_completion_stops_rates() {
        let mut r = Row::default();
        r.add(Transfer {
            phase: "upload data".into(),
            processed: 500,
            uploaded: 100,
            elapsed_ms: 1000,
            remote_read: 10,
            remote_reused: 90,
            ..Default::default()
        });
        r.add(Transfer {
            downloaded: 200,
            updated_ms: 10,
            ..Default::default()
        });
        assert_eq!((r.uploaded, r.downloaded, r.processed), (100, 200, 500));
        assert_eq!(
            r.average_rates().unwrap(),
            "Borg average   100 B/s sent   200 B/s received"
        );
        assert_eq!(r.reuse(), "90.0%");
        assert_eq!(r.active.unwrap().updated_ms, 10);
        assert_eq!(duration(61400), "1m01s");
        assert_eq!(size(1330000), "1.3 MB");
    }
}
