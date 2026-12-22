//! Measure declared guest checks concurrently with archival. They are observations,
//! never a reason to discard a recovery point or to hold the capture mutex.
use super::*;
use std::{
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
};

// Incus can report Running well before the VM is listening for ACPI events.
// Wait outside the capture mutex and before creating a quiescing journal.
pub(super) fn before_stop(instance: &PlannedInstance) -> Result<(), String> {
    if instance.kind != "virtual-machine" || instance.status != "Running" {
        return Ok(());
    }
    let name = &instance.name;
    let state: serde_json::Value = query(&format!("/1.0/instances/{name}/state?project=prod"))?;
    if let Some(stamp) = state["started_at"].as_str() {
        if let Ok(out) = Command::new("date").args(["-d", stamp, "+%s"]).output() {
            if let Ok(boot) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>() {
                if out.status.success()
                    && boot > 0
                    && operation_progress::now().saturating_sub(boot.saturating_mul(1000))
                        >= 120_000
                {
                    return Ok(());
                }
            }
        }
    }
    emit(name, Event::Phase("Waiting for VM".into()));
    eprintln!("{name}  checking that the VM has finished booting before graceful shutdown");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        if std::env::var_os("BACKUP_CANCEL_FILE").is_some_and(|path| Path::new(&path).exists()) {
            return Err("job cancelled before capture".into());
        }
        let out = Command::new("timeout")
            .args([
                "-k",
                "1",
                "3",
                "incus",
                "--force-local",
                "--project",
                PROJECT,
                "exec",
                name,
                "--",
                "systemctl",
                "is-system-running",
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        if matches!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "running" | "degraded"
        ) {
            emit(
                name,
                Event::Timing("boot wait".into(), start.elapsed().as_millis() as u64),
            );
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err("VM boot unconfirmed. No shutdown requested. Check the guest agent and retry.".into())
}

fn probe(instance: &PlannedInstance, stop: mpsc::Receiver<()>, start: Instant) -> Option<u64> {
    let kind = instance.identity.get("user.service.kind")?;
    let revision = instance.identity.get("user.service.revision")?;
    let config = backup_guests::lifecycle::config().ok()?;
    let spec = backup_guests::lifecycle::recovery_spec(&config, kind, revision).ok()?;
    if spec.health.is_empty() || spec.instance_type != instance.kind {
        return None;
    }
    while start.elapsed() < Duration::from_secs(120) {
        let mut ready = true;
        for check in &spec.health {
            if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                return None;
            }
            let ok = Command::new("timeout")
                .args([
                    "-k",
                    "1",
                    "3",
                    "incus",
                    "--force-local",
                    "--project",
                    PROJECT,
                    "exec",
                    &instance.name,
                    "--",
                ])
                .args(check)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .ok()?
                .success();
            if !ok {
                ready = false;
                break;
            }
        }
        if ready {
            return Some(start.elapsed().as_millis() as u64);
        }
        if !matches!(
            stop.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return None;
        }
    }
    None
}

pub(super) fn during<T>(
    instance: &PlannedInstance,
    start: Instant,
    archive: impl FnOnce() -> T,
) -> T {
    std::thread::scope(|scope| {
        let (done, stop) = mpsc::channel();
        scope.spawn(move || {
            if let Some(ms) = probe(instance, stop, start) {
                emit(
                    &instance.name,
                    Event::Timing("ready after restart".into(), ms),
                );
                eprintln!(
                    "{}  guest checks passed {} after restart",
                    instance.name,
                    operation_progress::duration(ms)
                );
            } else {
                eprintln!(
                    "{}  guest readiness unconfirmed during upload",
                    instance.name
                );
            }
        });
        let result = archive();
        drop(done);
        result
    })
}
