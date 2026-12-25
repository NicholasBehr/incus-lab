//! A capture can authorize one scheduled batch only. Re-discover under the
//! exclusive lock, including root generation and the exact volume mapping.
use super::*;
use backup_guests::{
    lifecycle::{self, upgrade},
    local::BackupSource,
};
use serde_json::{json, Value};
use std::io::Write;

const HOST: &str = "/etc/incus-automatic-host";
const GUESTS: &str = "/etc/incus-automatic-guests";
const PAUSE: &str = "/var/lib/incus-backup/automatic-paused";
const RECEIPT: &str = "/run/incus-backup/fleet-receipt.json";
type Batch = BTreeMap<String, Value>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn enabled(path: &str) -> Result<bool, String> {
    Ok(
        Path::new(path).try_exists().map_err(err)?
            && !Path::new(PAUSE).try_exists().map_err(err)?,
    )
}

pub fn machine(cmd: &[String], action: &str) -> bool {
    matches!(cmd, [bin,mode,op,id] if bin=="/run/current-system/sw/bin/backup" && mode=="_machine" && op==action && id.len()==32 && id.bytes().all(|b|b.is_ascii_hexdigit()))
}

fn fresh(since: u128, now: u128) -> bool {
    now.checked_sub(since)
        .is_some_and(|age| age <= 7_200_000_000_000)
}

fn receipts(
    store: &JournalStore,
    plan: &Plan,
    since: u128,
    window: Option<&str>,
) -> Result<Batch, String> {
    let records = store.pending()?;
    let bindings = registry::all()?;
    let mut batch = Batch::new();
    let now = lifecycle::stamp().map_err(err)?;
    for i in &plan.instances {
        let b = &bindings[registry::active(&bindings, &i.name)?];
        if !b.signed()
            || !i.violations.is_empty()
            || !matches!(i.status.as_str(), "Running" | "Stopped")
        {
            continue;
        }
        let identity = b.identity(i)?;
        let Some(j) = latest_matching_point(&records, i, &identity) else {
            continue;
        };
        if !backup_time(j).is_some_and(|t| t >= since && t <= now)
            || window.is_some_and(|w| j.window.as_deref() != Some(w))
        {
            continue;
        }
        let source = json!({"identity":i.identity,"volumes":i.volumes,"kind":i.kind,"binding":identity,"point":j.recovery_point});
        batch.insert(i.name.clone(), source);
    }
    Ok(batch)
}

pub fn dispatch(window: &str) -> Result<(), String> {
    let mut batch = Batch::new();
    let mut since = 0;
    operation_progress::record_job(&format!("dispatch {window}"), || {
        let store = capture_store(Path::new("/var/lib/incus-backup/journals"), true)?;
        let before = selected_plan(None)?;
        since = lifecycle::stamp().map_err(err)?;
        run_backup_locked(&store, None, Some(&before), CaptureMode::Scheduled(window))?;
        if enabled(GUESTS)? || (window == "night" && enabled(HOST)?) {
            batch = receipts(&store, &before, since, Some(window))?;
        }
        Ok(())
    })?;
    if batch.is_empty() {
        return Ok(());
    }
    // Release discovery can take the same lifecycle lock. Only start it in
    // the gap between the completed capture and the locked upgrade review.
    if Path::new("/etc/systemd/system/guest-image-sync.timer").exists()
        && !fs::metadata("/var/lib/incus-backup/releases.json")
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|mtime| mtime.elapsed().ok())
            .is_some_and(|age| age.as_secs() < 25 * 3600)
        && !Command::new("systemctl")
            .args(["start", "guest-image-sync.service"])
            .status()
            .is_ok_and(|s| s.success())
    {
        eprintln!("Release refresh failed. Deferring upgrades after successful backup.");
        return Ok(());
    }
    let mut child = Command::new(std::env::current_exe().map_err(err)?)
        .env_remove("BACKUP_PROGRESS_DIR")
        .args([
            "with-lock",
            "--wait",
            "--",
            "scheduled-upgrades",
            window,
            &since.to_string(),
        ])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(err)?;
    let sent = serde_json::to_writer(child.stdin.take().unwrap(), &batch);
    let status = child.wait().map_err(err)?;
    sent.map_err(err)?;
    if !status.success() {
        return Err("scheduled upgrade review or execution failed; inspect the window log".into());
    }
    Ok(())
}

pub fn verified_upgrade(store: &JournalStore, name: &str) -> Result<Value, String> {
    let start = lifecycle::stamp().map_err(err)?;
    run_backup_locked(store, Some(name), None, CaptureMode::AfterRotation)?;
    receipts(store, &selected_plan(Some(name))?, start, None)?
        .remove(name)
        .ok_or_else(|| "missing verified post-upgrade capture".into())
}

fn upgrade_one(
    store: &JournalStore,
    config: &lifecycle::Config,
    review: &upgrade::Review,
    mut receipt: Value,
    post: &std::sync::Mutex<()>,
) -> lifecycle::Result<()> {
    let name = &review.service;
    review.execute_automatic(config, |step, token| {
        if !enabled(GUESTS)? {
            return Err("automatic upgrades paused".into());
        }
        let live = selected_plan(Some(name))?;
        readiness::before_stop(&live.instances[0])?;
        let source = BackupSource::read(&lifecycle::query(PROJECT, &format!("instances/{name}"))?)?;
        let id = &receipt["identity"];
        if !live.instances[0].violations.is_empty()
            || receipt["volumes"] != json!(live.instances[0].volumes)
            || id["volatile.uuid"] != source.uuid
            || id["volatile.uuid.generation"] != source.generation
            || id["volatile.base_image"] != source.image
            || id["user.service.revision"] != source.revision
        {
            return Err("guest identity changed after backup".into());
        }
        let point = receipt["point"].as_str().ok_or("missing backup point")?;
        eprintln!("Using scheduled recovery point {point} for {name}");
        emit(name, Event::Phase(format!("Upgrading to {}", step.version)));
        lifecycle::apply_with_point(
            config,
            PROJECT,
            name,
            "upgrade",
            &step.image,
            lifecycle::Approvals {
                token: Some(token),
                backup_source: Some(&source),
            },
            Some(point.to_owned()),
        )?;
        // The capture journal has one writer. Rebuilds of other guests can
        // overlap this capture, but two capture batches must never overlap.
        emit(name, Event::Phase("Awaiting capture".into()));
        let _guard = post
            .lock()
            .map_err(|_| "post-upgrade capture interrupted")?;
        registry::refresh(name)?;
        receipt = verified_upgrade(store, name)?;
        lifecycle::trial::cleanup(name, &receipt["identity"])?;
        Ok(())
    })
}

pub fn locked(store: &mut JournalStore, args: &[String]) -> Result<(), String> {
    let [_, window, stamp] = args else {
        return Err("invalid scheduled batch".into());
    };
    let since = stamp.parse().map_err(err)?;
    if !backup_guests::policy::WINDOWS.contains(&window.as_str())
        || !fresh(since, lifecycle::stamp().map_err(err)?)
    {
        return Err("invalid or stale scheduled batch".into());
    }
    let batch: Batch = serde_json::from_reader(std::io::stdin().lock()).map_err(err)?;
    let plan = selected_plan(None)?;
    if batch.is_empty() || batch != receipts(store, &plan, since, Some(window))? {
        return Err("scheduled capture identity changed".into());
    }
    let mut reviews = Vec::new();
    let mut errors = Vec::new();
    if enabled(GUESTS)? {
        let config = lifecycle::config().map_err(err)?;
        for name in batch.keys() {
            match upgrade::automatic(&config, name) {
                Ok(Some(review)) => {
                    reviews.push(review);
                    if let Err(e) = lifecycle::trial::budget(&reviews) {
                        reviews.pop();
                        errors.push(format!("{name}: isolated upgrade deferred: {e}"));
                    }
                }
                Ok(None) => (),
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
        if !reviews.is_empty() {
            let workers = registry::settings()?
                .ok_or("missing per-instance settings")?
                .workers;
            let id = format!("scheduled-{stamp}");
            store.inherit_lock()?;
            store.begin_lifecycle_with_details(
                &id,
                args,
                json!({"reviews":reviews,"backups":batch}),
            )?;
            store.permit_lifecycle(&id)?;
            let post = std::sync::Mutex::new(());
            operation_progress::record_job(&format!("fleet upgrade {window}"), || {
                for review in &reviews {
                    emit(&review.service, Event::Queued);
                }
                let results = fleet::map(&reviews, workers, |review| {
                    let name = &review.service;
                    let result = upgrade_one(store, &config, review, batch[name].clone(), &post)
                        .map_err(|e| format!("{name}: {e}"));
                    emit(
                        name,
                        if result.is_ok() {
                            Event::Completed
                        } else {
                            Event::Failed
                        },
                    );
                    result
                });
                let failures: Vec<_> = results.into_iter().filter_map(Result::err).collect();
                if failures.is_empty() {
                    Ok(())
                } else {
                    Err(format!(
                        "{}\n{}",
                        failures.join("\n"),
                        store.lifecycle_guidance(&id)
                    ))
                }
            })?;
            store.resolve_lifecycle(&id)?;
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    if window == "night" && enabled(HOST)? && batch.len() == plan.instances.len() {
        let after = selected_plan(None)?;
        let points = receipts(store, &after, since, None)?;
        if points.keys().ne(batch.keys()) || points.len() != after.instances.len() {
            return Err("incomplete fleet after upgrades".into());
        }
        for (name, original) in &batch {
            if !reviews.iter().any(|r| r.service == *name) && points[name] != *original {
                return Err(format!("{name} changed during batch"));
            }
        }
        let tmp = format!("{RECEIPT}.{stamp}");
        let mut file = fs::File::create_new(&tmp).map_err(err)?;
        serde_json::to_writer(&mut file, &json!({"since":stamp,"points":points})).map_err(err)?;
        file.flush().map_err(err)?;
        fs::rename(tmp, RECEIPT).map_err(err)?;
        if !Command::new("systemctl")
            .args([
                "start",
                "--no-block",
                &format!("incus-host-auto@{stamp}.service"),
            ])
            .status()
            .map_err(err)?
            .success()
        {
            return Err("cannot queue automatic host review".into());
        }
    }
    Ok(())
}

pub fn verify_fleet(store: &JournalStore, stamp: &str) -> Result<(), String> {
    let since = stamp.parse().map_err(err)?;
    if !enabled(HOST)? || !fresh(since, lifecycle::stamp().map_err(err)?) {
        return Err("host upgrade paused, disabled or expired".into());
    }
    let expected: Value = serde_json::from_slice(&fs::read(RECEIPT).map_err(err)?).map_err(err)?;
    let plan = selected_plan(None)?;
    let points = receipts(store, &plan, since, None)?;
    if points.is_empty()
        || points.len() != plan.instances.len()
        || expected != json!({"since":stamp,"points":points})
    {
        return Err("fresh verified backup of every production guest required".into());
    }
    fs::remove_file(RECEIPT).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proof_expires_and_rejects_clock_reversal() {
        assert!(fresh(1, 7_200_000_000_001));
        assert!(!fresh(1, 7_200_000_000_002));
        assert!(!fresh(2, 1));
    }
}
