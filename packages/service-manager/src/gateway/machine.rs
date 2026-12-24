//! Host changes are pinned by store path, serialized by backup-guests, and
//! activated by a transient system service independent of the SSH session.
mod checks;
mod transaction;

use crate::{cli::BIN, protocol::*};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};

const CURRENT: &str = "/run/current-system";
const PROFILE: &str = "/nix/var/nix/profiles/system";
const ROOT: &str = "/var/lib/incus-backup/host";
const REPO: &str = "https://github.com/NicholasBehr/incus-lab.git";
const CHECKOUT: &str = "/home/admin/incus-lab";
const RUNNER: &str = "/run/current-system/sw/bin/backup-guests";

fn value(path: impl AsRef<Path>) -> Result<Value> {
    decode(fs::read(path)?)
}
fn read(program: &str, args: &[&str]) -> Result<String> {
    Ok(text(run(Command::new(program).args(args), b"")?)?
        .trim()
        .to_owned())
}
fn checked(cmd: &mut Command) -> Result<()> {
    require(
        cmd.status()?.success(),
        &format!(
            "{} failed. Inspect the output above.",
            cmd.get_program().to_string_lossy()
        ),
    )
}
fn current() -> Result<PathBuf> {
    Ok(fs::canonicalize(CURRENT)?)
}
fn machine() -> Result<String> {
    let id = fs::read_to_string("/etc/machine-id")?;
    Ok(hexid(id.trim(), 32)?.to_owned())
}

fn generation_paths() -> Result<BTreeMap<u64, PathBuf>> {
    let mut paths = BTreeMap::new();
    for entry in fs::read_dir("/nix/var/nix/profiles")? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("system-"))
            .and_then(|s| s.strip_suffix("-link"))
        else {
            continue;
        };
        if matches("[1-9][0-9]*", id) {
            paths.insert(id.parse()?, fs::canonicalize(entry.path())?);
        }
    }
    Ok(paths)
}
fn generations() -> Result<()> {
    let active = current()?;
    let selected = fs::read_link(PROFILE)?;
    let selected = selected.file_name().ok_or("Missing boot profile")?;
    let mut shown = false;
    println!("GENERATION    RUNNING  BOOT  REVISION  SYSTEM");
    for (id, path) in generation_paths()?.iter().rev() {
        let revision = revision_for(path);
        let running = !shown && *path == active;
        shown |= running;
        let boot = selected == std::ffi::OsStr::new(&format!("system-{id}-link"));
        println!(
            "{id:<14}{:<9}{:<6}{revision}  {}",
            if running { "yes" } else { "-" },
            if boot { "yes" } else { "-" },
            path.display()
        );
    }
    Ok(())
}
// Display-only provenance for systems installed outside the guarded updater.
// Each immutable store path has its own atomic cache entry. Never change
// transaction history or use a cached label to select an upgrade.
const LABELS: &str = "/var/cache/incus-host-releases";
fn cache_match(dir: &Path, running: &Path, expected: &Path, rev: &str) -> Result<()> {
    if running != expected {
        return Ok(());
    }
    revision(rev)?;
    fs::create_dir_all(dir)?;
    save(
        &dir.join(running.file_name().ok_or("Missing system name")?),
        &json!({"system":running,"revision":rev}),
    )
}
fn cached_revision(dir: &Path, system: &Path) -> Option<String> {
    let label = value(dir.join(system.file_name()?)).ok()?;
    let rev = label["revision"].as_str()?;
    (label["system"] == system.to_str()? && revision(rev).is_ok()).then(|| rev.to_owned())
}
fn revision_for(system: &Path) -> String {
    value(Path::new(ROOT).join("revisions.json"))
        .ok()
        .and_then(|v| {
            v[system.to_string_lossy().as_ref()]
                .as_str()
                .map(String::from)
        })
        .or_else(|| {
            value(system.join("etc/incus-platform.json"))
                .ok()
                .and_then(|v| v["revision"].as_str().map(String::from))
        })
        .filter(|rev| revision(rev).is_ok())
        .or_else(|| cached_revision(Path::new(LABELS), system))
        .unwrap_or_else(|| "unknown".into())
}
fn revision(rev: &str) -> Result<()> {
    require(
        matches("[a-f0-9]{40}|[a-f0-9]{64}", rev),
        "Supply a full independently reviewed Git revision.",
    )
}
fn setup(requested: Option<&str>) -> Result<()> {
    if let Some(rev) = requested {
        revision(rev)?;
    }
    require(
        !transaction::busy()?,
        "Inspect deploy host pending before setup.",
    )?;
    checks::doctor(None)?;
    approve("Configure the persistent admin checkout and enroll GitHub on this host?")?;
    checked(Command::new("enroll-service").args(["enroll", "github"]))?;
    let (rev, _) = verified_release(&checks::host()?, requested)?;
    println!("Verified main release {rev}");
    checked(Command::new(RUNNER).args(["with-lock", "--", BIN, "_machine", "setup", &rev]))?;
    checks::doctor(None)?;
    println!(
        "Checkout ready at {rev}. Backup timers remain under the reviewed host configuration."
    );
    Ok(())
}

fn setup_locked(rev: &str) -> Result<()> {
    revision(rev)?;
    require(!transaction::busy()?, "Host transition pending")?;
    verified_release(&checks::host()?, Some(rev))?;
    let git = |args: &[&str]| {
        let mut cmd = Command::new("runuser");
        cmd.current_dir("/home/admin")
            .args(["-u", "admin", "--", "git"])
            .args(args);
        cmd
    };
    if !Path::new(CHECKOUT).try_exists()? {
        checked(git(&["clone", REPO, CHECKOUT]).env(
            "GIT_DEFAULT_HASH",
            if rev.len() == 64 { "sha256" } else { "sha1" },
        ))?;
    }
    let get = |args: &[&str]| text(run(&mut git(&[&["-C", CHECKOUT][..], args].concat()), &[])?);
    require(
        get(&["remote", "get-url", "origin"])?.trim() == REPO
            && get(&["status", "--porcelain"])?.trim().is_empty(),
        "The admin checkout must be clean and use the canonical origin.",
    )?;
    checked(&mut git(&[
        "-C", CHECKOUT, "fetch", "--quiet", "origin", "main",
    ]))?;
    get(&["merge-base", "--is-ancestor", rev, "FETCH_HEAD"])?;
    checked(&mut git(&[
        "-C", CHECKOUT, "checkout", "--quiet", "--detach", rev,
    ]))?;
    require(
        get(&["rev-parse", "HEAD"])?.trim() == rev,
        "Unexpected checkout revision",
    )?;
    checked(Command::new("enroll-service").arg("status"))
}

// Build from the reviewed commit itself. Never evaluate the mutable admin
// checkout as root. The out-link keeps the closure alive until we pin the
// transaction under /nix/var/nix/gcroots.
fn build(rev: &str, host: &str, link: &Path, latest: bool) -> Result<PathBuf> {
    revision(rev)?;
    name(host)?;
    let source = tempfile::tempdir()?;
    let git = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.current_dir(source.path()).args(args);
        cmd
    };
    checked(&mut git(&[
        "init",
        "--quiet",
        if rev.len() == 64 {
            "--object-format=sha256"
        } else {
            "--object-format=sha1"
        },
    ]))?;
    println!("Fetching main and checking ancestry for {}", &rev[..12]);
    checked(&mut git(&[
        "fetch",
        "--quiet",
        "--no-tags",
        REPO,
        "refs/heads/main",
    ]))?;
    if latest {
        require(
            text(run(&mut git(&["rev-parse", "FETCH_HEAD"]), b"")?)?.trim() == rev,
            "main moved or has no verified release at its tip. Retry after CI.",
        )?;
    }
    checked(&mut git(&[
        "merge-base",
        "--is-ancestor",
        rev,
        "FETCH_HEAD",
    ]))?;
    checked(&mut git(&["checkout", "--quiet", "--detach", rev]))?;
    require(
        text(run(&mut git(&["rev-parse", "HEAD"]), b"")?)?.trim() == rev,
        "Fetched commit did not match requested revision",
    )?;
    // Use path: for Git SHA-256 worktrees. Keep repository internals out
    // of the store and the evaluated source, matching the CI export.
    let metadata = tempfile::tempdir()?;
    fs::rename(
        source.path().join(".git"),
        metadata.path().join("repository"),
    )?;
    println!(
        "Evaluating and building {host} at {}. The running system remains active.",
        &rev[..12]
    );
    let started = std::time::Instant::now();
    checked(
        Command::new("nix")
            .current_dir(source.path())
            .args([
                "build",
                "--no-update-lock-file",
                "--no-write-lock-file",
                "--max-jobs",
                "1",
                "--cores",
                "1",
                &format!("path:.#nixosConfigurations.{host}.config.system.build.toplevel"),
                "--out-link",
            ])
            .arg(link),
    )?;
    println!(
        "Build finished in {:.1}s. Checking the attested system path.",
        started.elapsed().as_secs_f64()
    );
    Ok(fs::canonicalize(link)?)
}

fn verified_release(host: &str, selector: Option<&str>) -> Result<(String, String)> {
    let (rev, expected) = crate::release::host(host, selector)?;
    if let Err(error) = cache_match(Path::new(LABELS), &current()?, Path::new(&expected), &rev) {
        eprintln!("Could not cache verified host revision ({error})");
    }
    Ok((rev, expected))
}

fn release(host: &str, selector: Option<&str>, link: &Path) -> Result<(PathBuf, String)> {
    if let Some(rev) = selector {
        revision(rev)?;
    }
    let (rev, expected) = verified_release(host, selector)?;
    revision(&rev)?;
    require(
        selector.is_none_or(|v| v == rev),
        "Release revision mismatch",
    )?;
    println!("Verified host release {host}  {rev}  {expected}");
    let target = PathBuf::from(expected);
    if target != current()? {
        require(
            build(&rev, host, link, selector.is_none())? == target,
            "The local Nix system differs from the attested host release.",
        )?;
    }
    Ok((target, rev))
}
fn prepare(action: &str, selector: &str, plan: bool, trial: bool) -> Result<()> {
    require(
        !transaction::busy()?,
        "Inspect deploy host pending before another change.",
    )?;
    let from = current()?;
    let host = checks::host()?;
    checks::doctor(None)?;
    let build_dir = tempfile::tempdir()?;
    let (target, rev) = if action == "upgrade" {
        release(
            &host,
            (!selector.is_empty()).then_some(selector),
            &build_dir.path().join("result"),
        )?
    } else {
        valid("[1-9][0-9]*", selector)?;
        let target = generation_paths()?
            .remove(&selector.parse()?)
            .ok_or("Unknown local host generation")?;
        let rev = revision_for(&target);
        (target, rev)
    };
    println!(
        "Host {host}   {action}\nRunning {}  {}\nTarget  {rev}  {}",
        if action == "upgrade" && from == target {
            rev.clone()
        } else {
            revision_for(&from)
        },
        from.display(),
        target.display()
    );
    if from == target {
        println!("Already running this system.");
        return Ok(());
    }
    let (boot, recognized) = transaction::automatic::preview(&from, &target)?;
    let self_confirm = action == "upgrade" && !trial && !boot && recognized;
    let guests = checks::guests()?;
    println!(
        "Affected production services  {}",
        guests
            .as_object()
            .ok_or("Missing guest inventory")?
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    if boot {
        println!("Boot changes. Stage the generation and reboot separately with console access. All services will stop.");
    } else if self_confirm {
        println!("Live activation. Guests stay running. The host will check health twice over 15 seconds, then commit or attempt rollback. Use --trial for independent confirmation.");
    } else {
        println!("Temporary activation. Units may restart and interrupt access. Reconnect and confirm within five minutes or the previous system will be restored.");
    }
    println!(
        "Recovery  select the previous generation at the console. Persistent data stays in place."
    );
    if plan {
        return Ok(());
    }
    approve("Reviewed this exact target and its migrations, with independent console recovery available?")?;
    transaction::start(from, target, rev, boot, guests, self_confirm)
}
pub(super) fn execute(args: &[&str]) -> Result<()> {
    match args {
        ["doctor"] => checks::doctor(None),
        ["generations"] => generations(),
        ["setup"] => setup(None),
        ["setup", rev] => setup(Some(rev)),
        ["pause"] => transaction::automatic::set_paused(true),
        ["resume"] => transaction::automatic::set_paused(false),
        ["upgrade", tail @ ..] => {
            let options = tail.strip_suffix(&["--plan"]).unwrap_or(tail);
            let revision = options.strip_suffix(&["--trial"]).unwrap_or(options);
            require(revision.len() <= 1, "Unexpected host arguments")?;
            prepare(
                "upgrade",
                revision.first().copied().unwrap_or(""),
                options.len() != tail.len(),
                revision != options,
            )
        }
        ["rollback", generation] | ["rollback", generation, "--plan"] => {
            prepare("rollback", generation, args.len() == 3, true)
        }
        ["pending"] => transaction::pending(),
        [op @ ("reboot" | "confirm" | "expire"), id] => transaction::signal(op, hexid(id, 32)?),
        _ => Err("Unknown host operation".into()),
    }
}
pub(super) fn internal(args: &[&str]) -> Result<()> {
    transaction::worker(args)
}

#[cfg(test)]
mod label_tests {
    use super::*;
    #[test]
    fn label_requires_exact_running_system_and_valid_revision() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let running = Path::new("/nix/store/one");
        let other = Path::new("/nix/store/two");
        let rev = "a".repeat(64);
        cache_match(root, running, other, &rev).unwrap();
        assert_eq!(cached_revision(root, running), None);
        assert_eq!(cached_revision(root, other), None);
        cache_match(root, running, running, &rev).unwrap();
        assert_eq!(cached_revision(root, running), Some(rev));
        assert_eq!(cached_revision(root, Path::new("/tmp/one")), None);
        fs::write(root.join("one"), "broken").unwrap();
        assert_eq!(cached_revision(root, running), None);
        assert!(cache_match(root, running, running, "unknown").is_err());
    }
}
