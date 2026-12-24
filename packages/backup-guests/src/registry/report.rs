//! One read-only projection for deployment, operator and monitoring clients.
use super::*;
use operation_progress::{duration, local_time, size, Row, Summary};
use serde_json::{json, Value};

// Performance observations are optional. Never infer protection or a
// successful verification from job telemetry.
#[derive(Clone, Copy)]
pub(crate) struct Job<'a> {
    pub(crate) summary: &'a Summary,
    pub(crate) row: &'a Row,
}

impl Job<'_> {
    pub(crate) fn elapsed(self) -> String {
        let end = self.row.ended_ms.unwrap_or(self.summary.finished_ms);
        match end.checked_sub(self.row.started_ms) {
            Some(ms) if self.row.started_ms != 0 => duration(ms),
            _ => "—".into(),
        }
    }

    fn observations(self, previous: Option<Job<'_>>) -> Value {
        let row = self.row;
        let hash_rate = row.hashed.saturating_mul(1000).checked_div(row.hash_ms);
        let growth = previous
            .filter(|p| p.row.processed > 0 && row.processed > 0)
            .map(|p| i128::from(row.processed) - i128::from(p.row.processed))
            .and_then(|v| i64::try_from(v).ok());
        json!({"root_receipt_reused":row.image_cached,"hashed_bytes":row.hashed,
            "reused_bytes":row.reused,"hash_bytes_per_second":hash_rate,
            "logical_bytes":row.processed,"logical_change_bytes":growth})
    }
    fn outcome(self) -> &'static str {
        match self.row.phase.as_str() {
            "Completed" => "completed",
            "Failed" => "failed",
            _ => "incomplete",
        }
    }
}

#[derive(Default)]
pub(crate) struct JobIndex<'a> {
    latest: BTreeMap<&'a str, Job<'a>>,
    previous: BTreeMap<&'a str, Job<'a>>,
    pub(crate) captures: BTreeMap<&'a str, Job<'a>>,
}

impl<'a> JobIndex<'a> {
    pub(crate) fn new(saved: &'a [Summary]) -> Self {
        let mut index = Self::default();
        // saved() is newest first. A later failed job must not overwrite
        // measurements for the last successfully published archive.
        let mut newer = BTreeMap::new();
        for summary in saved {
            for (service, row) in &summary.services {
                let job = Job { summary, row };
                if summary.command.starts_with("fleet ") {
                    continue;
                }
                index.latest.entry(service).or_insert(job);
                if let Some(archive) = row.archive.as_deref() {
                    if !index.captures.contains_key(archive) && job.outcome() == "completed" {
                        if let Some(next) = newer.insert(service, archive) {
                            index.previous.insert(next, job);
                        }
                    }
                    index.captures.entry(archive).or_insert(job);
                }
            }
        }
        index
    }
}

fn snapshot(root: &Path) -> Result<(Vec<Binding>, Vec<Journal>, Option<Value>)> {
    let records = if Path::new(ROOT).try_exists().map_err(|e| e.to_string())? {
        all()?
    } else {
        vec![]
    };
    if !root.try_exists().map_err(|e| e.to_string())? {
        return Ok((records, vec![], None));
    }
    private(root, true)?;
    let marker = match fs::read(root.join(".lifecycle")) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|e| e.to_string())?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    Ok((records, JournalStore::inspect(root)?, marker))
}

fn freshness(last: u64, due: Option<u64>, now: u64, grace: u64) -> &'static str {
    match due {
        _ if last > now => "clock_error",
        Some(t) if last < t && now.saturating_sub(t) >= grace => "overdue",
        Some(t) if last < t => "due",
        _ => "current",
    }
}

fn inspect(
    b: &Binding,
    i: &PlannedInstance,
    journals: &[Journal],
    cfg: &Settings,
    now: u64,
    remote: bool,
    info: &mut Value,
) -> Result<&'static str> {
    if !i.violations.is_empty() {
        return Err("service contract violation".into());
    }
    let (policy, version, upgrade) = b.deployment(i)?;
    info["upgrade_policy"] = json!(upgrade.label());
    info["automatic"] = json!(if cfg.scheduling {
        upgrade.state().unwrap_or("unknown")
    } else {
        "disabled"
    });
    info["version"] = json!(version);
    let id = b.identity(i)?;
    info["repository_check"] = json!(backup_guests::archive::RepositoryCheck::load(
        &id.repository_id
    ));
    let mut due = None;
    let mut next = None;
    let mut overdue_cutoff = None;
    for window in &policy.windows {
        let (start, end) = window_bounds(&cfg.windows[window], u128::from(now) * 1_000_000_000)?;
        due = due.max(Some((start / 1_000_000_000) as u64));
        // Grace for this window must never mask a missed earlier one.
        let cutoff = now.saturating_sub(cfg.grace_seconds);
        let eligible = if start / 1_000_000_000 <= u128::from(cutoff) {
            start
        } else {
            let civil = Command::new("date")
                .env("TZ", "Europe/Zurich")
                .args(["--date", &format!("@{cutoff}"), "+%F"])
                .output()
                .map_err(|e| e.to_string())?;
            if !civil.status.success() {
                return Err("invalid grace period".into());
            }
            let date = String::from_utf8(civil.stdout).map_err(|e| e.to_string())?;
            let clock = &cfg.windows[window];
            let candidate = calendar_time(date.trim(), clock)?;
            if candidate / 1_000_000_000 <= u128::from(cutoff) {
                candidate
            } else {
                calendar_time(&format!("{} -1 day", date.trim()), clock)?
            }
        };
        overdue_cutoff = overdue_cutoff.max(Some((eligible / 1_000_000_000) as u64));
        next = Some(next.map_or(end, |t: u128| t.min(end)));
    }
    info["windows"] = json!(policy.windows);
    info["retention"] = json!(policy.retention.flags()?.join(" ").replace("--keep-", ""));
    info["next_window"] = json!(next.map(|t| (t / 1_000_000_000) as u64));
    info["window_start"] = json!(due);
    info["image"] = json!(id.image);
    info["revision"] = json!(id.revision);
    match check_capacity(i) {
        Ok(pools) => {
            info["pools"] = json!(pools);
            info["capacity"] = json!("ok");
        }
        Err(_) => info["capacity"] = json!("low_or_unknown"),
    }
    let pending = journals
        .iter()
        .find(|j| j.instance == i.name && !matches!(j.phase, Phase::Cleaned | Phase::Abandoned));
    info["pending_since"] = json!(pending
        .and_then(backup_time)
        .map(|t| (t / 1_000_000_000) as u64));
    info["pending_phase"] = json!(pending.map(|j| j.phase));
    let pending = pending.is_some();
    let Some(point) = latest_matching_point(journals, i, &id) else {
        return Ok(if pending {
            "pending"
        } else if journals.iter().any(|j| {
            j.phase == Phase::Cleaned && j.binding.as_ref().is_some_and(|v| v.service_id == b.id)
        }) {
            "changed"
        } else {
            "unbacked"
        });
    };
    let t = backup_time(point).ok_or("missing capture timestamp")?;
    let last = (t / 1_000_000_000) as u64;
    info["last_capture"] = json!(last);
    if let Ok(record) = backup_guests::rolling::read(&i.name, &point.recovery_point) {
        if record.journal == *point {
            if let Ok(used) = record.check() {
                info["local_snapshot"] = json!(point.recovery_point);
                info["local_exclusive_bytes"] = json!(used);
            }
        }
    }
    let archive = format!(
        "{}--prod--{}--{}",
        host_name()?,
        i.name,
        point.recovery_point
    );
    info["archive"] = json!(archive);
    let baseline = backup_guests::archive::verification_baseline(&id.repository_id, &archive);
    if let Some((full, _)) = &baseline {
        info["full_read"] = json!(full);
        info["verification"] = json!(
            if now.checked_sub(*full).is_some_and(|age| age < 40 * 86400) {
                "recent"
            } else {
                "expired"
            }
        );
    }
    info["rotation_verification"] = json!(if cfg.incremental_rotation
        && b.signed()
        && !pending
        && info["verification"] == "recent"
    {
        "incremental candidate"
    } else {
        "full"
    });
    if pending {
        return Ok("pending");
    }
    if remote {
        info["catalog"] = json!("failed");
        let client = b.available_client(cfg)?;
        let (repo, inventory) = client.repository_inventory(false)?;
        let image = format!("incus-image--sha256-{}", id.image);
        if repo != id.repository_id
            || !baseline
                .as_ref()
                .is_some_and(|(_, hash)| inventory.get(&archive) == Some(hash))
            || !inventory.contains_key(&image)
        {
            return Err("missing or changed recovery pair".into());
        }
        info["repository_id"] = json!(repo);
        info["archive_id"] = json!(inventory[&archive]);
        info["image_archive_id"] = json!(inventory[&image]);
        info["catalog"] = json!("matched");
    }
    if overdue_cutoff.is_some_and(|t| last < t) {
        return Ok("overdue");
    }
    Ok(freshness(last, due, now, cfg.grace_seconds))
}

pub fn status(only: Option<&str>, json_output: bool, details: bool, mode: &str) -> Result<()> {
    let cfg = settings()?.ok_or(
        "per-instance status requires enrollment mode. Use history --latest for shared backups",
    )?;
    if only.is_some_and(|s| !name_is_safe(s)) {
        return Err("unsafe service name".into());
    }
    let remote = matches!(mode, "doctor" | "migration");
    if remote {
        load_environment()?;
    }
    // A capture can advance while independent service rows are being read.
    // Retry local inspection only, never a mutation or a remote data check.
    for _ in 0..3 {
        if status_attempt(&cfg, only, json_output, details, mode, remote)?.is_some() {
            return Ok(());
        }
    }
    Err("backup state is changing. Retry status".into())
}

// The timer queue is display-only. Protection deadlines use the contract.
fn queued_timers() -> Vec<Value> {
    Command::new("systemctl")
        .args([
            "list-timers",
            "--all",
            "--output=json",
            "backup-guests-window@*.timer",
            "backup-guests-verify.timer",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice(&out.stdout).ok())
        .unwrap_or_default()
}

fn dispatch(row: &Value, timers: &[Value], now: u64) -> Option<u64> {
    let windows = row["windows"].as_array()?;
    timers
        .iter()
        .filter_map(|timer| {
            let window = timer["unit"]
                .as_str()?
                .strip_prefix("backup-guests-window@")?
                .strip_suffix(".timer")?;
            let time = timer["next"].as_u64()? / 1_000_000;
            (time >= now
                && time <= now.saturating_add(26 * 3600)
                && windows.iter().any(|w| w == window))
            .then_some(time)
        })
        .min()
}

// Display-only identification of a live transaction. Never use this to
// grant access to the locked operation or imply a remote check succeeded.
fn host_command(marker: &Value) -> Option<&str> {
    let id = marker["command"][3].as_str()?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let action @ ("apply" | "confirm" | "reboot" | "expire" | "automatic" | "auto-resume") =
        marker["command"][2].as_str()?
    else {
        return None;
    };
    (marker["command"] == json!(["/run/current-system/sw/bin/backup", "_machine", action, id]))
        .then_some(id)
}
fn lock_owner(owner: u32) -> bool {
    fs::read_link(format!("/proc/{owner}/exe")).is_ok_and(|exe| {
        exe.starts_with("/nix/store")
            && exe
                .file_name()
                .is_some_and(|name| name == ".backup-guests-wrapped" || name == "backup-guests")
    })
}
fn host_phase(state: &Value, id: &str, machine: &str) -> Option<Value> {
    let phase = state["phase"].as_str()?;
    (state["id"] == id
        && state["machine"] == machine
        && !machine.is_empty()
        && matches!(
            phase,
            "activating" | "validating" | "trial" | "committing" | "reverting"
        ))
    .then(|| json!({"id":id,"phase":phase}))
}
fn host_operation(marker: &Value) -> Option<Value> {
    let id = host_command(marker)?;
    let owner = marker["id"].as_str()?.rsplit_once('-')?.1.parse().ok()?;
    if !lock_owner(owner) {
        return None;
    }
    let machine = fs::read_to_string("/etc/machine-id").ok()?;
    ["pending", "automatic"].into_iter().find_map(|kind| {
        let bytes = fs::read(format!("/var/lib/incus-backup/host/{kind}.json")).ok()?;
        host_phase(&serde_json::from_slice(&bytes).ok()?, id, machine.trim())
    })
}

// Only the detached activator's direct health child can satisfy its
// own preflight under the lock. Other readers still fail the gate.
fn own_host_check(marker: &Value) -> bool {
    let Ok(id) = std::env::var("INCUS_HOST_HEALTH_OWNER") else {
        return false;
    };
    if host_command(marker) != Some(id.as_str()) {
        return false;
    }
    let parent = |path: &str| {
        fs::read_to_string(path)
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("PPid:")?.trim().parse::<u32>().ok())
    };
    let Some(pid) = parent("/proc/self/status") else {
        return false;
    };
    let Some(owner) = parent(&format!("/proc/{pid}/status")) else {
        return false;
    };
    marker["id"]
        .as_str()
        .is_some_and(|s| s.ends_with(&format!("-{owner}")))
        && lock_owner(owner)
}

fn status_attempt(
    cfg: &Settings,
    only: Option<&str>,
    json_output: bool,
    details: bool,
    mode: &str,
    remote: bool,
) -> Result<Option<()>> {
    let root = Path::new("/var/lib/incus-backup/journals");
    let initial = snapshot(root)?;
    let plan = run_plan(only)?;
    if initial != snapshot(root)? {
        return Ok(None);
    }
    let (records, journals, marker) = &initial;
    let blocked = marker
        .as_ref()
        .is_some_and(|m| mode != "health" || !own_host_check(m));
    let operation = marker.as_ref().filter(|_| blocked).and_then(host_operation);
    let now = UNIX_EPOCH.elapsed().map_err(|e| e.to_string())?.as_secs();
    let names: BTreeSet<_> = records
        .iter()
        .map(|b| &b.name)
        .chain(plan.instances.iter().map(|i| &i.name))
        .filter(|n| only.is_none_or(|s| s == n.as_str()))
        .collect();
    let names = names.into_iter().collect::<Vec<_>>();
    let timers = if cfg.scheduling {
        queued_timers()
    } else {
        Vec::new()
    };
    let next_check = timers
        .iter()
        .find(|t| t["unit"] == "backup-guests-verify.timer")
        .and_then(|t| t["next"].as_u64())
        .filter(|t| *t != u64::MAX)
        .map(|t| t / 1_000_000)
        .filter(|t| *t >= now);
    let mut rows = fleet::map(&names, cfg.read_workers, |&name| {
        let live = plan.instances.iter().find(|i| i.name == *name);
        let b = records
            .iter()
            .find(|b| !b.retired && b.name == *name)
            .or_else(|| {
                records
                    .iter()
                    .find(|b| b.name == *name && b.uuid.starts_with("recovery:"))
            });
        let mut info = json!({"name":name,"service_id":b.map(|b|&b.id),"repository":b.map(Binding::path),
            "operation_id":marker.as_ref().map(|m|&m["id"]).cloned().unwrap_or_else(||json!(b.map(|b|&b.id))),
            "instance":live.map(|i|&i.status),"guest_setup":"unchecked","verification":"unknown","catalog":"unchecked",
            "signed":b.is_some_and(|b|b.attested),"image":b.and_then(|b|b.reservation_revision.as_ref().map(|v|&v.1))});
        let (phase, reason, next) = match (b, live) {
            _ if blocked && operation.is_none() => (
                "blocked",
                "lifecycle lock or unresolved marker",
                "backup run --plan".into(),
            ),
            (Some(b), None) if b.reserved() => (
                if b.repo.is_some() {
                    "provision"
                } else {
                    "escrow"
                },
                "reserved deployment",
                format!("deploy resume {name}"),
            ),
            (Some(b), None) if b.retired => (
                "restore",
                "imported identity",
                format!("backup history {name} --details"),
            ),
            (Some(_), None) => (
                "blocked",
                "bound instance missing",
                "inspect Incus and recovery inventory".into(),
            ),
            (None, None) => (
                "retired",
                "no live instance",
                "backup-admin recover-host --plan PROFILE.json".into(),
            ),
            (None, Some(_)) => (
                "enroll",
                "no binding",
                format!("backup enroll {name} (workstation)"),
            ),
            (Some(b), Some(_)) if b.reserved() || b.retired => (
                "blocked",
                "unbound instance",
                "inspect lifecycle state".into(),
            ),
            (Some(b), Some(_)) if b.repo.is_none() => (
                "escrow",
                "pending enrollment",
                format!("backup enroll {name} (workstation)"),
            ),

            (Some(b), Some(i)) => {
                match inspect(b, i, journals, cfg, now, remote && !blocked, &mut info) {
                    Ok(state) => {
                        info["protection"] = json!(state);
                        match state {
                            "current" | "due" if info["verification"] == "recent" => (
                                "protected",
                                "local capture completed",
                                format!("backup status {name} --details"),
                            ),
                            "clock_error" => (
                                "blocked",
                                "future capture timestamp",
                                "check host clock".into(),
                            ),
                            "pending" => (
                                "capture",
                                "capture pending",
                                format!("backup run {name} --plan"),
                            ),
                            _ => (
                                "capture",
                                "fresh verified capture required",
                                format!("backup run {name}"),
                            ),
                        }
                    }
                    Err(_) => (
                        "blocked",
                        "check identity, policy and recovery pair",
                        format!("backup run {name} --plan"),
                    ),
                }
            }
        };
        if phase == "capture"
            && info["last_capture"].is_number()
            && info["verification"] != "recent"
            && info["protection"] != "pending"
        {
            info["protection"] = json!("unverified");
        }
        if info["protection"].is_null() {
            info["protection"] = json!(if phase == "escrow" && live.is_some() {
                "enrolling"
            } else {
                phase
            });
        }
        if details
            && live.is_some_and(|i| i.status == "Running" && i.violations.is_empty())
            && !blocked
        {
            let ok = Command::new("timeout")
                .args([
                    "--kill-after=2s",
                    "10s",
                    "incus",
                    "--force-local",
                    "--project",
                    PROJECT,
                    "exec",
                    name,
                    "--",
                    "/run/current-system/sw/bin/enroll-service",
                    "status",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|v| v.success());
            info["guest_setup"] = json!(if ok { "ready" } else { "unconfirmed" });
        }
        info["phase"] = json!(phase);
        info["reason"] = json!(reason);
        info["reason_code"] = if info["catalog"] == "failed" {
            json!("catalog_failed")
        } else if info["capacity"] == "low_or_unknown" {
            json!("capacity")
        } else if phase == "capture"
            && info["last_capture"].is_number()
            && info["verification"] != "recent"
        {
            json!("baseline_required")
        } else {
            info["protection"].clone()
        };
        info["retryable"] = json!(!matches!(phase, "blocked" | "retired"));
        info["next"] = json!(next);
        info["next_dispatch"] = json!(dispatch(&info, &timers, now));
        info["healthy"] = json!(
            phase == "retired"
                || (phase == "protected"
                    && info["capacity"] == "ok"
                    && (!remote || info["catalog"] == "matched")
                    && (mode != "migration" || info["signed"] == true))
        );
        if let Some(op) = &operation {
            info["host_operation"] = op.clone();
            info["phase"] = json!("blocked");
            info["healthy"] = json!(false);
            info["retryable"] = json!(false);
            info["automatic"] = json!("held");
            info["reason_code"] = json!("host_operation");
            info["reason"] = json!("Host activation in progress");
            info["next"] = json!("deploy host pending");
        }
        info
    });
    if initial != snapshot(root)? {
        return if remote {
            Err("backup state changed during inspection. Retry".into())
        } else {
            Ok(None)
        };
    }
    let orphaned = journals
        .iter()
        .filter(|j| {
            only.is_none_or(|n| n == j.instance)
                && !matches!(j.phase, Phase::Cleaned | Phase::Abandoned)
                && !plan.instances.iter().any(|i| i.name == j.instance)
        })
        .count();
    let healthy = orphaned == 0
        && !blocked
        && rows.iter().all(|r| r["healthy"] == true)
        && rows.iter().any(|r| r["phase"] != "retired");
    let saved = operation_progress::saved();
    let jobs = JobIndex::new(&saved);
    for r in &mut rows {
        if let Some(name) = r["archive"].as_str() {
            if let Some(job) = jobs
                .captures
                .get(name)
                .filter(|job| job.outcome() == "completed")
            {
                let observations = job.observations(jobs.previous.get(name).copied());
                r["capture_metrics"] = observations;
            }
        }
    }
    if json_output {
        println!(
            "{}",
            json!({"schema":1,"services":rows,"healthy":healthy,"orphaned_captures":orphaned,"scheduling":cfg.scheduling,"checked_at":now,"next_full_check":next_check,"host_operation":operation,"grace_seconds":cfg.grace_seconds})
        );
    } else if healthy
        && matches!(mode, "doctor" | "health")
        && std::env::var("INCUS_HOST_PREFLIGHT").as_deref() == Ok("1")
    {
        let count = rows.iter().filter(|r| r["phase"] != "retired").count();
        let evidence = if remote {
            "remote catalogs and images matched"
        } else {
            "local evidence only"
        };
        println!("Backup preflight   {count} protected   {evidence}   Details: backup {mode}");
        if !cfg.scheduling {
            println!("Scheduled capture timers are disabled.")
        }
    } else {
        if let Some(op) = &operation {
            println!("Host {} {} holds the lifecycle lock. Local freshness only. See deploy host pending.", op["phase"].as_str().unwrap(),op["id"].as_str().unwrap());
        }

        let width = rows
            .iter()
            .filter_map(|r| r["name"].as_str())
            .map(str::len)
            .max()
            .unwrap_or(0)
            .max(12);
        println!(
            "{:width$}  {:9}  {:9}  {:12}  {:19}  {:10}  {:10}  WINDOWS",
            "SERVICE",
            "VERSION",
            "INSTANCE",
            "PROTECTION",
            "LAST CAPTURE (HOST)",
            "BASELINE",
            "LAST JOB"
        );
        for r in &rows {
            let text = |key: &str| r[key].as_str().unwrap_or("-");
            let time = |key: &str| {
                r[key]
                    .as_u64()
                    .map(lifecycle::restore::capture_time)
                    .unwrap_or_else(|| "-".into())
            };
            let job = jobs.latest.get(text("name")).copied().filter(|j| {
                j.row
                    .archive
                    .as_deref()
                    .is_none_or(|archive| archive == text("archive"))
                    || j.outcome() != "completed"
            });
            let local = |key: &str| {
                r[key]
                    .as_u64()
                    .map(local_time)
                    .unwrap_or_else(|| "-".into())
            };
            let windows = r["windows"]
                .as_array()
                .map(|v| {
                    if v.is_empty() {
                        "manual".into()
                    } else {
                        v.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    }
                })
                .unwrap_or_else(|| "-".into());
            println!(
                "{:width$}  {:9}  {:9}  {:12}  {:19}  {:10}  {:10}  {}",
                text("name"),
                r.get("version")
                    .map_or("-", |v| backup_guests::archive::release_label(v.as_str())),
                text("instance"),
                text("protection"),
                local("last_capture"),
                text("verification"),
                job.map_or("—", Job::outcome),
                windows
            );
            if details || remote || only.is_some() {
                let scrub = r["repository_check"]["time"]
                    .as_u64()
                    .map(lifecycle::restore::capture_time)
                    .unwrap_or_else(|| "unknown".into());
                println!(
                    "  Repository {}   Catalog {}   Capacity {}
  Last capture {}   Full capture baseline {}   Last full repository check {scrub}
  {}   Retention {}",
                    text("repository"),
                    text("catalog"),
                    text("capacity"),
                    time("last_capture"),
                    time("full_read"),
                    if !cfg.scheduling {
                        "Scheduling disabled".into()
                    } else if r["next_dispatch"].is_u64() {
                        format!("Next dispatch {} host time", local("next_dispatch"))
                    } else {
                        format!(
                            "Next window opens {} host time (timer unavailable)",
                            local("next_window")
                        )
                    },
                    text("retention")
                );
                if let Some(job) = job {
                    println!(
                        "  Last job {}   {}   {}   {} sent   {} received   {} verification reuse",
                        job.summary.id,
                        job.summary.command,
                        job.elapsed(),
                        size(job.row.uploaded),
                        size(job.row.downloaded),
                        job.row.reuse()
                    );
                }
                let metrics = &r["capture_metrics"];
                if let Some(hashed) = metrics["hashed_bytes"].as_u64() {
                    let speed = metrics["hash_bytes_per_second"]
                        .as_u64()
                        .map(|rate| format!(" at {}/s", size(rate)))
                        .unwrap_or_default();
                    let change = metrics["logical_change_bytes"]
                        .as_i64()
                        .map(|delta| {
                            format!(
                                "   Logical change {}{}",
                                if delta < 0 { "-" } else { "+" },
                                size(delta.unsigned_abs())
                            )
                        })
                        .unwrap_or_default();
                    println!(
                        "  Root image receipt reused {}   Snapshot hashed {}{}   {} reused{}",
                        if metrics["root_receipt_reused"] == true {
                            "yes"
                        } else {
                            "no"
                        },
                        size(hashed),
                        speed,
                        size(metrics["reused_bytes"].as_u64().unwrap_or_default()),
                        change
                    );
                }
                if let Some(used) = r["local_exclusive_bytes"].as_u64() {
                    println!(
                        "  Local ZFS  {}   {:.1} MiB exclusive",
                        text("local_snapshot"),
                        used as f64 / 1048576.0
                    );
                } else {
                    println!("  Local ZFS  unavailable");
                }
            }
            if details {
                println!(
                    "  Guest setup {}   Service ID {}   Signed {}",
                    text("guest_setup"),
                    text("service_id"),
                    r["signed"]
                );
                if let Some(mode) = r["rotation_verification"].as_str() {
                    println!("  Pre-rotation volume verification   {mode}");
                }
                if r["guest_setup"] == "unconfirmed" {
                    println!("  Check enroll-service status inside the guest.");
                }
            }
            if r["pending_phase"].is_string() {
                println!(
                    "  Pending {} since {}",
                    text("pending_phase"),
                    time("pending_since")
                );
            }
            if r["healthy"] != true && operation.is_none() {
                println!(
                    "  {}   Next   {}",
                    if mode == "migration" && r["phase"] == "protected" && r["signed"] != true {
                        "Signed enrollment required"
                    } else if r["capacity"] == "low_or_unknown" {
                        "Check pool capacity"
                    } else {
                        text("reason")
                    },
                    text("next")
                );
            }
        }
        if details || remote || only.is_some() {
            let mut seen = BTreeSet::new();
            for (name, pool) in rows.iter().filter_map(|r| r["pools"].as_object()).flatten() {
                if seen.insert(name) {
                    println!(
                        "Local pool {name}   {} used   {} free   {} backup reserve",
                        size(pool["used"].as_u64().unwrap()),
                        size(pool["free"].as_u64().unwrap()),
                        size(pool["reserve"].as_u64().unwrap())
                    );
                }
            }
        }
        if (details || remote || only.is_some()) && cfg.scheduling {
            println!(
                "Next full repository check   {}",
                next_check
                    .map(|t| format!("{} host time", local_time(t)))
                    .unwrap_or_else(|| "timer unavailable".into())
            );
        }
        if orphaned > 0 {
            println!("Unresolved captures without a live service: {orphaned}. Inspect backup run --plan.");
        }
        if !cfg.scheduling {
            println!("Scheduled capture timers are disabled.")
        }
        if !remote {
            println!("Local evidence only. Use backup doctor to check remote archive and image metadata.")
        }
    }
    if mode == "deployment-status" {
        return Ok(Some(()));
    }
    if rows.is_empty() && only.is_some() {
        return Err("unknown service".into());
    }
    let failed = if mode == "status" {
        blocked
            || orphaned > 0
            || rows.iter().any(|r| {
                matches!(
                    r["phase"].as_str(),
                    Some("enroll" | "blocked" | "restore" | "provision" | "escrow")
                )
            })
    } else {
        !healthy
    };
    if failed && operation.is_some() {
        return Err(
            "lifecycle operations held during host activation. See deploy host pending".into(),
        );
    }
    if failed {
        return Err("protection requires attention".into());
    }
    Ok(Some(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_status_requires_matching_command_machine_operation_and_active_phase() {
        let id = "a".repeat(32);
        let mut marker =
            json!({"command":["/run/current-system/sw/bin/backup", "_machine", "apply", id]});
        assert_eq!(host_command(&marker), Some(id.as_str()));
        marker["command"][2] = json!("run");
        assert!(host_command(&marker).is_none());
        let mut state = json!({"id":id,"machine":"machine","phase":"trial"});
        assert!(host_phase(&state, &id, "machine").is_some());
        assert!(host_phase(&state, "other", "machine").is_none());
        assert!(host_phase(&state, &id, "other").is_none());
        state["phase"] = json!("failed");
        assert!(host_phase(&state, &id, "machine").is_none());
    }
    #[test]
    fn pending_dispatch_wins_over_next_nominal_window() {
        let row = json!({"windows":["night","afternoon"],"next_window":9000});
        let timers = json!([
            {"unit":"backup-guests-window@morning.timer","next":1500000000},
            {"unit":"backup-guests-window@night.timer","next":9_000_000_000_u64},
            {"unit":"backup-guests-window@afternoon.timer","next":2000000000}
        ]);
        assert_eq!(dispatch(&row, timers.as_array().unwrap(), 1000), Some(2000));
        assert_eq!(dispatch(&row, timers.as_array().unwrap(), 2100), Some(9000));
        assert_eq!(dispatch(&row, &[], 1000), None);
    }
    #[test]
    fn history_follows_the_archive_while_status_follows_the_latest_attempt() {
        let job = |id: &str, command: &str, phase: &str, archive: Option<&str>| Summary {
            id: id.into(),
            command: command.into(),
            started_ms: 1000,
            finished_ms: 9000,
            state: "failed".into(),
            services: BTreeMap::from([(
                "fixture".into(),
                Row {
                    phase: phase.into(),
                    archive: archive.map(str::to_owned),
                    started_ms: 2000,
                    ended_ms: Some(6500),
                    ..Default::default()
                },
            )]),
        };
        let saved = [
            job("deploy", "fleet upgrade", "Completed", None),
            job("new", "run", "Failed", None),
            job("old", "run", "Completed", Some("fixture-archive")),
            job("older", "run", "Completed", Some("previous-archive")),
        ];
        let jobs = JobIndex::new(&saved);
        assert_eq!(jobs.latest["fixture"].outcome(), "failed");
        let capture = jobs.captures["fixture-archive"];
        assert_eq!(capture.summary.id, "old");
        assert_eq!(jobs.previous["fixture-archive"].summary.id, "older");
        assert!(capture.observations(None)["logical_change_bytes"].is_null());
        assert_eq!(capture.outcome(), "completed");
        assert_eq!(capture.elapsed(), "4.5s");
        assert!(!jobs.captures.contains_key("another-archive"));
    }

    #[test]
    fn freshness_respects_grace_manual_and_clock() {
        assert_eq!(freshness(1, Some(10), 14, 5), "due");
        assert_eq!(freshness(1, Some(10), 15, 5), "overdue");
        assert_eq!(freshness(10, Some(10), 15, 5), "current");
        assert_eq!(freshness(1, None, 100, 5), "current");
        assert_eq!(freshness(101, None, 100, 5), "clock_error");
    }
}
