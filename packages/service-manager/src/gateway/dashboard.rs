//! Follow host-owned state. Detaching this renderer never stops the worker.
use super::*;
use operation_progress::{duration, now, size, Summary};
use std::collections::BTreeMap;

fn unique<'a>(prefix: &str, ids: impl Iterator<Item = &'a str>) -> Result<String> {
    let mut matches = ids.filter(|s| s.starts_with(prefix));
    let id = matches
        .next()
        .ok_or("Unknown job. Check jobs for recent IDs.")?;
    require(
        matches.next().is_none(),
        "Ambiguous job prefix. Supply more characters.",
    )?;
    Ok(id.into())
}

pub(super) fn resolve(prefix: &str, fleet: bool) -> Result<String> {
    let rows = all(fleet)?;
    unique(prefix, rows.iter().map(|r| r.id.as_str()))
}
pub(super) fn all(fleet: bool) -> Result<Vec<Summary>> {
    let mut jobs: BTreeMap<_, _> = operation_progress::saved()
        .into_iter()
        .filter(|s| s.command.starts_with("fleet ") == fleet)
        .map(|s| (s.id.clone(), s))
        .collect();
    if Path::new(JOBS).exists() {
        for entry in fs::read_dir(JOBS)? {
            let path = entry?.path();
            if !path.join("command").is_file() {
                continue;
            }
            let id = hexid(
                path.file_name()
                    .and_then(|x| x.to_str())
                    .ok_or("Invalid job")?,
                16,
            )?;
            let cmd = fs::read_to_string(path.join("command"))?;
            if cmd.starts_with("fleet ") != fleet {
                continue;
            }
            if jobs.get(id).is_some_and(|row| row.state != "interrupted") {
                continue;
            }
            let job = Job(id);
            jobs.insert(id.into(), job.snapshot(&job.state()?)?);
        }
    }
    let mut list: Vec<_> = jobs.into_values().collect();
    list.sort_by_key(|s| std::cmp::Reverse(s.started_ms));
    Ok(list)
}

fn totals(job: &Summary) -> (u64, u64) {
    job.services
        .values()
        .fold((0, 0), |(tx, rx), r| (tx + r.uploaded, rx + r.downloaded))
}
fn completion(job: &Summary) -> String {
    if job.services.is_empty() {
        return "—".into();
    }
    let done = job
        .services
        .values()
        .filter(|r| r.ended_ms.is_some())
        .count();
    format!("{done}/{}", job.services.len())
}
fn elapsed(job: &Summary) -> String {
    duration(
        if job.finished_ms == 0 {
            now()
        } else {
            job.finished_ms
        }
        .saturating_sub(job.started_ms),
    )
}
pub(super) fn jobs(fleet: bool, json: bool) -> Result<()> {
    let rows = all(fleet)?;
    let mut out = io::stdout().lock();
    if json {
        writeln!(out, "{}", json!({"schema":1,"jobs":rows}))?;
        return Ok(());
    }
    writeln!(
        out,
        "{:16}  {:12}  {:8}  {:10}  {:10}  DONE   COMMAND",
        "JOB", "STATE", "ELAPSED", "SENT", "RECEIVED"
    )?;
    for r in rows {
        let (tx, rx) = totals(&r);
        let bytes = |v| {
            if r.services.is_empty() || (tx == 0 && rx == 0) {
                "—".into()
            } else {
                size(v)
            }
        };
        writeln!(
            out,
            "{}  {:12}  {:8}  {:10}  {:10}  {:5}  {}",
            r.id,
            r.state,
            elapsed(&r),
            bytes(tx),
            bytes(rx),
            completion(&r),
            r.command.trim_start_matches("fleet ")
        )?;
    }
    Ok(())
}

fn work_counter(t: &operation_progress::Transfer) -> String {
    if t.idle_ms >= 60_000 {
        return format!("  No measured progress for {}", duration(t.idle_ms));
    }
    let (Some(done), Some(total)) = (t.done, t.total) else {
        return String::new();
    };
    if total == 0 || done > total {
        return String::new();
    }
    let mut label = format!(
        "  {done}/{total} {} ({:.1}%)",
        t.unit.as_deref().unwrap_or(""),
        100. * done as f64 / total as f64
    );
    // Only extrapolate within one native Borg pass. The size of the next
    // archive and the number of bytes deduplication will skip are unknown.
    if done > 0 && done < total && t.work_ms >= 5_000 && t.idle_ms < 15_000 {
        let remaining = (total - done) as f64 * t.work_ms as f64 / done as f64;
        label += &format!("   phase ETA ~{}", duration(remaining as u64));
    }
    label
}

fn frame(job: &Summary, active: bool, color: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let at = now();
    let fleet = job.command.starts_with("fleet ");
    let tool = if fleet { "deploy" } else { "backup" };
    let (tx, rx) = totals(job);
    let name_width = job
        .services
        .keys()
        .map(String::len)
        .max()
        .unwrap_or(0)
        .clamp(12, 36);
    let cmd = job.command.trim_start_matches("fleet ");
    lines.push(format!(
        "{} {}   {}   {}   {}",
        tool.to_uppercase(),
        cmd,
        job.id,
        job.state,
        elapsed(job)
    ));
    if job.services.is_empty() {
        lines.push(if active {
            "Waiting for host worker or lock…".into()
        } else {
            "No per-service measurements available".into()
        });
    } else {
        lines.push(format!(
            "{:name_width$}  {:19}  {:>11}  {:>11}  {:>7}  {:>7}",
            "SERVICE", "PHASE", "UPLOAD", "DOWNLOAD", "ELAPSED", "OFFLINE"
        ));
    }
    for (name, row) in &job.services {
        let mut phase = row.phase.clone();
        let mut up = "—".to_string();
        let mut down = up.clone();
        let mut counter = String::new();
        if let Some(t) = row.active.as_ref().filter(|_| active) {
            let age = at.saturating_sub(t.updated_ms);
            if age > 15000 {
                phase = "No recent sample".into()
            } else {
                phase = t.phase.clone();
                counter = work_counter(t);
                if t.upload_bps > 0 {
                    up = format!("{}/s", size(t.upload_bps));
                }
                if t.download_bps > 0 {
                    down = format!("{}/s", size(t.download_bps));
                }
            }
        } else if row.ended_ms.is_some() || !active {
            up = size(row.uploaded);
            down = size(row.downloaded);
        }
        let end = row
            .ended_ms
            .unwrap_or(if active { at } else { job.finished_ms });
        let time = if row.started_ms == 0 {
            "—".into()
        } else {
            duration(end.saturating_sub(row.started_ms))
        };
        let offline = match row.offline_since_ms {
            Some(start) if active && row.ended_ms.is_none() => {
                duration(row.downtime_ms + at.saturating_sub(start))
            }
            Some(_) => "open".into(),
            None if row.downtime_ms > 0 => duration(row.downtime_ms),
            None => "—".into(),
        };
        if !active && row.ended_ms.is_none() && phase == "Queued" {
            phase = "Skipped".into();
        }
        let style = match phase.as_str() {
            "Completed" => "32",
            "Failed" => "31",
            "Queued" => "90",
            _ => "36",
        };
        let label = format!("{phase:19.19}");
        let label = if color {
            format!("\x1b[{style}m{label}\x1b[0m")
        } else {
            label
        };
        lines.push(format!(
            "{name:name_width$}  {label}  {up:>11}  {down:>11}  {time:>7}  {offline:>7}"
        ));
        if let Some((from, to)) = &row.versions {
            let note = if row.rolled_back {
                "   paired rollback completed"
            } else {
                ""
            };
            lines.push(format!("  Step {from} → {to}{note}"));
        }
        if !active {
            if let Some(rates) = row.average_rates() {
                lines.push(format!("  {rates}"));
            }
        }
        if !counter.is_empty() {
            lines.push(counter);
        }
        if !active || job.services.len() == 1 || row.active.as_ref().is_some_and(|t| t.hashed > 0) {
            let cached = if row.image_cached {
                "   image cached"
            } else {
                ""
            };
            if row.processed > 0 || row.remote_read + row.remote_reused > 0 || row.image_cached {
                lines.push(format!(
                    "  Processed {}   verification reuse {}{cached}",
                    size(row.processed),
                    row.reuse()
                ));
            }
            if row.hashed + row.reused > 0 {
                let mut text = format!(
                    "  Snapshot hashed {}   reused {}",
                    size(row.hashed),
                    size(row.reused)
                );
                if row.hash_ms > 0 && row.hashed > 0 {
                    text += &format!(
                        "   avg {}/s",
                        size(row.hashed.saturating_mul(1000) / row.hash_ms)
                    );
                }
                lines.push(text);
            }
            if !row.timings_ms.is_empty() {
                let timings: Vec<_> = row
                    .timings_ms
                    .iter()
                    .map(|(label, time)| format!("{label} {}", duration(*time)))
                    .collect();
                for chunk in timings.chunks(3) {
                    lines.push(format!("  {}", chunk.join("   ")));
                }
            }
        }
    }
    if job
        .services
        .values()
        .any(|r| r.downtime_ms > 0 || r.offline_since_ms.is_some())
    {
        lines.push(
            "Offline sums stop requests through normal Incus restart, excluding app warmup.".into(),
        );
    }
    lines.push(format!(
        "Sent {}   Received {}   Finished {}",
        size(tx),
        size(rx),
        completion(job)
    ));
    if active {
        lines.push(format!(
            "Ctrl+C detaches   {tool} follow {}   --log for details",
            job.id
        ));
    }
    lines
}

#[derive(Default)]
struct Screen(usize);
impl Screen {
    fn draw(&mut self, lines: Vec<String>, active: bool) -> Result<()> {
        let mut win = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCGWINSZ writes one winsize into the supplied buffer.
        unsafe {
            libc::ioctl(1, libc::TIOCGWINSZ, &mut win);
        }
        let width = if win.ws_col == 0 {
            120
        } else {
            usize::from(win.ws_col).saturating_sub(1)
        };
        let mut out = io::stdout().lock();
        if self.0 > 0 {
            write!(out, "\x1b[{}F\x1b[J", self.0)?;
        }
        self.0 = 0;
        if !active {
            // A completed summary may scroll. Never truncate the last services.
            writeln!(out, "{}", lines.join("\n"))?;
            out.flush()?;
            return Ok(());
        }
        for line in lines.into_iter().take(if win.ws_row < 3 {
            32
        } else {
            usize::from(win.ws_row) - 1
        }) {
            let mut visible = 0;
            let mut escape = false;
            for c in line.chars() {
                if c == '\x1b' {
                    escape = true;
                }
                if !escape {
                    if visible >= width {
                        break;
                    }
                    visible += 1;
                }
                write!(out, "{c}")?;
                if c == 'm' {
                    escape = false;
                }
            }
            writeln!(out, "\x1b[0m")?;
            self.0 += 1;
        }
        out.flush()?;
        Ok(())
    }
}
impl Job<'_> {
    fn snapshot(&self, state: &str) -> Result<Summary> {
        Ok(operation_progress::snapshot(&self.path(), state)?)
    }
    pub(super) fn persist(&self, state: &str) -> Result<()> {
        Ok(operation_progress::persist(&self.snapshot(state)?)?)
    }
    pub(super) fn follow(&self, mode: Option<&str>) -> Result<()> {
        let tty = io::stdout().is_terminal()
            && std::env::var_os("BACKUP_PLAIN").is_none()
            && std::env::var("TERM").as_deref() != Ok("dumb");
        let mut screen = Screen::default();
        let mut last_plain = None;
        loop {
            let job = if self.path().join("command").is_file() {
                if !self.path().join("schedule").exists() && mode == Some("--log") {
                    return self.log();
                }
                self.snapshot(&self.state()?)?
            } else {
                operation_progress::saved()
                    .into_iter()
                    .find(|s| s.id == self.0)
                    .ok_or("Job has expired")?
            };
            let active = job.finished_ms == 0;
            if mode == Some("--json") {
                writeln!(io::stdout().lock(), "{}", json!({"schema":1,"job":job}))?;
            } else {
                let lines = frame(&job, active, tty && std::env::var_os("NO_COLOR").is_none());
                if tty {
                    screen.draw(lines, active)?
                } else {
                    let phases = job
                        .services
                        .iter()
                        .map(|(name, row)| (name.clone(), row.phase.clone()))
                        .collect::<Vec<_>>();
                    let tick = now() / 15_000;
                    if !active || last_plain.as_ref() != Some(&(tick, phases.clone())) {
                        writeln!(io::stdout().lock(), "{}", lines.join("\n"))?;
                        last_plain = Some((tick, phases));
                    }
                }
            }
            if !active {
                if job.state == "completed" {
                    return Ok(());
                }
                if mode.is_none() && self.path().exists() && !self.path().join("schedule").exists()
                {
                    return self.log();
                }
                return Err(format!(
                    "Job {} {}. Inspect the service before retrying.",
                    self.0, job.state
                )
                .into());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefixes_must_be_unique_and_validated() {
        let ids = ["0123456789abcdef", "0123457789abcdef"];
        assert!(unique("012345", ids.into_iter()).is_err());
        assert_eq!(unique("0123456", ids.into_iter()).unwrap(), ids[0]);
        assert!(validate(&["follow", "01234"]).is_err());
        assert!(validate(&["follow", "012345", "--json"]).is_ok());
        assert!(validate(&["fleet", "follow", "012345", "--log"]).is_ok());
        assert!(validate(&["cancel", "012345", "--json"]).is_err());
    }
    #[test]
    fn dashboard_only_reports_live_samples_and_known_totals() {
        let mut job = Summary {
            id: "0123456789abcdef".into(),
            command: "run photos".into(),
            started_ms: now(),
            finished_ms: 0,
            state: "active".into(),
            services: Default::default(),
        };
        let row = job.services.entry("photos".into()).or_default();
        row.active = Some(operation_progress::Transfer {
            phase: "upload data".into(),
            upload_bps: 12300000,
            updated_ms: now(),
            ..Default::default()
        });
        let render = |j: &Summary| frame(j, true, false).join("\n");
        let text = render(&job);
        assert!(text.contains("12.3 MB/s") && !text.contains('%') && !text.contains('\x1b'));
        let sample = job
            .services
            .get_mut("photos")
            .unwrap()
            .active
            .as_mut()
            .unwrap();
        assert!(!text.contains(" 0 B/s"));
        sample.done = Some(2);
        sample.work_ms = 10_000;
        sample.total = Some(4);
        assert!(render(&job).contains("50.0%") && render(&job).contains("phase ETA ~10.0s"));
        let sample = job
            .services
            .get_mut("photos")
            .unwrap()
            .active
            .as_mut()
            .unwrap();
        sample.done = Some(5);
        assert!(!render(&job).contains("ETA") && !render(&job).contains('%'));
        let sample = job
            .services
            .get_mut("photos")
            .unwrap()
            .active
            .as_mut()
            .unwrap();
        sample.done = Some(2);
        sample.idle_ms = 61_000;
        assert!(render(&job).contains("No measured progress") && !render(&job).contains("ETA"));
        job.services
            .get_mut("photos")
            .unwrap()
            .active
            .as_mut()
            .unwrap()
            .updated_ms = 0;
        assert!(render(&job).contains("No recent sample") && !render(&job).contains("MB/s"));
    }
}
