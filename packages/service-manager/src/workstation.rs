//! Workstation-only protocol entry points. Agent and vault access stay here.
use crate::{console, maintenance, protocol::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    io::BufReader,
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    process::{Child, ChildStdin, ChildStdout},
    time::Instant,
};
mod enrollment;
mod fleet;
mod onboarding;
mod recovery;
mod storage;
mod vault;
pub use enrollment::session;
pub use fleet::{check_machine, fleet_command, fleet_profiles, reviewed_snapshot};
pub use onboarding::{profile, select_keys, terminal};
pub use recovery::{inspect_point, migration_snapshot, point_time, recover, recovery_plan};
pub(crate) use storage::storage_command;
pub use storage::{check_access, storage_config, transaction};
use storage::{transport, writer_instructions};
pub use vault::vault_records;
pub(crate) use vault::{item_id, items, vault_json};

const RELAY: &str = "/run/current-system/sw/bin/backup-enroll-relay";
fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("HOME")
            .filter(|p| !p.is_empty())
            .ok_or("missing HOME")?,
    ))
}
fn private_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(dir)?;
    Ok(())
}
fn locked_state(req: &Value) -> Result<(PathBuf, fs::File)> {
    let dir = home()?
        .join(".local/state/backup-admin")
        .join(name(s(&req["trust"]["host"])?)?)
        .join(hexid(s(&req["id"])?, 32)?);
    private_dir(&dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("lock"))?;
    file.try_lock()
        .map_err(|_| "another workstation operation holds the service lock")?;
    Ok((dir, file))
}
fn yes(q: &str) -> Result<bool> {
    Ok(matches!(
        prompt(&format!("{q} [y/N] > "))?
            .to_ascii_lowercase()
            .as_str(),
        "yes" | "y"
    ))
}
fn row_number(answer: &str, len: usize) -> Option<usize> {
    if !matches("[1-9][0-9]{0,7}", answer) {
        return None;
    }
    answer
        .parse::<usize>()
        .ok()
        .filter(|i| *i <= len)
        .map(|i| i - 1)
}

fn tailscale(address: &str) -> Command {
    let mut cmd = Command::new("tailscale");
    cmd.args(["ssh", &format!("admin@{address}")])
        .env_clear()
        .process_group(0);
    for key in ["PATH", "HOME", "LANG", "TERM", "USER"] {
        if let Some(v) = env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd
}

// Preserve interactive Tailscale diagnostics on stderr, never forward vault or agent variables.
struct Relay(Child);
impl Drop for Relay {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            // This child owns a new process group, including its SSH transport.
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.wait();
        }
    }
}
impl Relay {
    fn wait(&mut self, timeout: u64) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(timeout) {
            if let Some(status) = self.0.try_wait()? {
                return require(status.success(), "Tailscale SSH relay failed");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err("Tailscale SSH relay timed out".into())
    }
}
fn tailscale_query(address: &str, args: &[&str]) -> Result<String> {
    let mut child = Relay(
        tailscale(address)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let out = child.0.stdout.take().ok_or("missing relay output")?;
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut bytes = vec![];
            out.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        });
        let result = child.wait(180);
        drop(child);
        result?;
        let bytes = reader.join().map_err(|_| "relay output failed")??;
        require(bytes.len() <= LIMIT, "oversized relay output")?;
        text(bytes)
    })
}
pub fn connect(
    cfg: &Value,
    service: &str,
    exchange: impl FnOnce(&mut BufReader<ChildStdout>, &mut ChildStdin) -> Result<()>,
) -> Result<()> {
    let mut child = Relay(
        tailscale(s(&cfg["hostAddress"])?)
            .args([
                "-T",
                "-a",
                "-oClearAllForwardings=yes",
                "-oControlPath=none",
                RELAY,
                name(service)?,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut reader = BufReader::new(child.0.stdout.take().ok_or("missing relay output")?);
    let mut writer = child.0.stdin.take().ok_or("missing relay input")?;
    exchange(&mut reader, &mut writer)?;
    drop(writer);
    child.wait(3)
}

fn profile_args<'a>(
    action: &str,
    args: &'a [&'a str],
    default: &'a Path,
) -> Result<(&'a Path, &'a [&'a str])> {
    match args {
        [] => Ok((default, args)),
        [arg]
            if matches!(action, "audit" | "revoked")
                || (action == "enroll" && !arg.contains(['.', '/'])) =>
        {
            Ok((default, args))
        }
        [path, rest @ ..] => {
            require(!path.starts_with('-'), "Expected a reviewed profile path.")?;
            Ok((Path::new(path), rest))
        }
    }
}

pub fn main(args: &[String]) -> Result<()> {
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let (&action, rest) = args.split_first().ok_or("missing workstation action")?;
    if action == "compact" && rest == ["--rehearse"] {
        return maintenance::rehearse();
    }

    let default = home()?.join(".config/backup-admin/profile.json");
    let temp = tempfile::tempdir()?;
    let work = temp.path();
    match (action, rest) {
        ("init", [] | [_]) => {
            return onboarding::setup(rest.first().map_or(&default, Path::new), work)
        }
        ("profile", ["escrow", paths @ ..]) if paths.len() <= 1 => {
            terminal()?;
            let path = paths.first().map_or(default.as_path(), Path::new);
            let cfg = profile(path)?;
            println!(
                "Public profile {}\nHost {} Storage {}",
                path.display(),
                s(&cfg["trust"]["host"])?,
                s(&cfg["trust"]["storage"])?
            );
            approve(&format!(
                "Save or verify {} in 1Password vault {}?",
                onboarding::document_title(&cfg)?,
                s(&cfg["trust"]["vault"])?
            ))?;
            return onboarding::escrow_profile(&cfg);
        }
        ("evidence" | "compact", _) => {
            let (importing, params) = if action == "evidence" {
                match rest {
                    ["import", a @ ..] => (true, a),
                    ["export", a @ ..] => (false, a),
                    _ => return Err("invalid evidence action".into()),
                }
            } else {
                (false, rest)
            };
            let (path, sid, folder) = match params {
                [sid, folder] => (default.as_path(), *sid, *folder),
                [path, sid, folder] => (Path::new(path), *sid, *folder),
                _ => return Err("Expected a service ID and evidence directory.".into()),
            };
            let cfg = profile(path)?;
            hexid(sid, 32)?;
            terminal()?;
            if action == "evidence" {
                let expected = importing
                    .then(|| prompt("Independent latest audit digest > "))
                    .transpose()?;
                return maintenance::copy(
                    &cfg,
                    sid,
                    Path::new(folder),
                    importing,
                    expected.as_deref(),
                );
            }
            select_keys(&cfg, work)?;
            return maintenance::operate(
                &cfg,
                work,
                action,
                Some(sid),
                Some(Path::new(folder)),
                false,
            );
        }
        _ => (),
    }
    let plan = matches!(action, "maintenance" | "recover-host") && rest.first() == Some(&"--plan");
    let rest = if plan { &rest[1..] } else { rest };
    let (path, rest) = profile_args(action, rest, &default)?;
    let cfg = profile(path)?;
    select_keys(&cfg, work)?;
    match (action, rest) {
        ("check-profile", []) => {
            onboarding::check_relay(s(&cfg["hostAddress"])?, s(&cfg["trust"]["host"])?)?;
            println!("Tailscale admin account, logical host and relay verified.");
            Ok(())
        }
        ("audit" | "revoked" | "maintenance" | "status", _) => {
            let (review, params) = if matches!(action, "audit" | "revoked") {
                let (&file, ids) = rest.split_last().ok_or("missing review path")?;
                ((file != "--interactive").then_some(Path::new(file)), ids)
            } else {
                (None, rest)
            };
            let selected = match params {
                [] if action == "status" => None,
                [] => Some(recovery::maintenance_service(&cfg)?),
                [sid] => Some(hexid(sid, 32)?.to_owned()),
                _ => return Err("unexpected service selection".into()),
            };
            maintenance::operate(&cfg, work, action, selected.as_deref(), review, false)
        }
        ("rotate-writer", [] | [_]) => {
            let sid = match rest.first() {
                Some(sid) => hexid(sid, 32)?.to_owned(),
                None => recovery::maintenance_service(&cfg)?,
            };
            recover(&cfg, work, Some(&sid), None, false, true, false)
        }
        ("recover-host", []) => recover(&cfg, work, None, None, !plan, false, false),
        ("recover-host", [sid]) if plan => {
            recover(&cfg, work, Some(hexid(sid, 32)?), None, false, false, false)
        }
        ("recover-host", [sid, archive]) if !plan => recover(
            &cfg,
            work,
            Some(hexid(sid, 32)?),
            Some(archive),
            false,
            false,
            false,
        ),
        ("enroll", [] | [_]) => {
            let service = match rest.first() {
                Some(v) => name(v)?.to_owned(),
                None => onboarding::pending(s(&cfg["hostAddress"])?)?,
            };
            connect(&cfg, &service, |reader, writer| {
                session(reader, writer, &cfg, &service, work, None).map(|_| ())
            })
        }
        _ => Err("invalid workstation command".into()),
    }
}

// Bound independent repository reads, sharing the queue so a slow repository
// never blocks the next available worker. Publish results in input order.
pub(crate) fn parallel<'a, T: Sync, U: Send>(
    rows: &'a [T],
    f: impl Fn(&'a T) -> Result<U> + Sync,
) -> Result<Vec<Result<U>>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let mut results = std::thread::scope(|scope| -> Result<Vec<_>> {
        let mut jobs = Vec::new();
        for _ in 0..rows.len().min(4) {
            jobs.push(std::thread::Builder::new().spawn_scoped(scope, || {
                let mut done = vec![];
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(row) = rows.get(index) else { break };
                    done.push((index, f(row)));
                }
                done
            })?);
        }
        let mut out = Vec::with_capacity(rows.len());
        for job in jobs {
            out.extend(job.join().map_err(|_| "repository worker failed")?);
        }
        Ok(out)
    })?;
    results.sort_unstable_by_key(|(index, _)| *index);
    Ok(results.into_iter().map(|(_, result)| result).collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_profile_paths_are_never_services() -> Result<()> {
        let default = Path::new("default");
        assert_eq!(
            profile_args("enroll", &["paperless"], default)?,
            (default, &["paperless"][..])
        );
        for path in ["custom.json", "./paperless"] {
            assert_eq!(profile_args("enroll", &[path], default)?.0, Path::new(path));
        }
        assert_eq!(profile_args("audit", &["review.json"], default)?.0, default);
        assert!(profile_args("recover-host", &["--bad"], default).is_err());
        Ok(())
    }
}
