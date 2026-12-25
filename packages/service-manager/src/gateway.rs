mod dashboard;
mod machine;
use crate::{
    cli::{validate, Operation, BIN, DEPLOY, HELP},
    deployment,
    protocol::*,
};
use std::os::unix::fs::DirBuilderExt;
use std::{io::IsTerminal, os::unix::process::CommandExt};
pub(crate) const DEPLOY_BIN: &str = "/run/current-system/sw/bin/deploy-guest";
pub(crate) fn runner() -> Command {
    Command::new(
        std::env::var_os("BACKUP_HOST_RUNNER")
            .unwrap_or_else(|| "/run/current-system/sw/bin/backup-guests".into()),
    )
}
const JOBS: &str = operation_progress::LIVE;
// Only the operator-facing run opts into reuse. Deployment, adoption and
// lifecycle callers of the low-level runner keep its full-read default.
fn runner_args<'a>(args: &[&'a str]) -> Vec<&'a str> {
    if args[0] != "run" {
        return args.to_vec();
    }
    if args.contains(&"--full") {
        return args.iter().copied().filter(|&a| a != "--full").collect();
    }
    let mut out = args.to_vec();
    out.push("--incremental");
    out
}

#[cfg(test)]
#[test]
fn run_reuse_is_explicit_at_the_runner_boundary() {
    assert_eq!(
        runner_args(&["run", "app"]),
        ["run", "app", "--incremental"]
    );
    assert_eq!(
        runner_args(&["run", "--full", "app", "--plan"]),
        ["run", "app", "--plan"]
    );
    assert_eq!(runner_args(&["verify", "app"]), ["verify", "app"]);
}

struct Job<'a>(&'a str);
impl Job<'_> {
    fn path(&self) -> PathBuf {
        Path::new(JOBS).join(self.0)
    }
    fn unit(&self) -> String {
        format!("backup-console-{}.service", self.0)
    }
    fn state(&self) -> Result<String> {
        if self.path().join("schedule").exists() {
            let lease = fs::File::open(self.path().join("schedule"))?;
            return Ok(match lease.try_lock() {
                Err(fs::TryLockError::WouldBlock) => "active",
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
                Ok(()) => match fs::read_to_string(self.path().join("exit")).as_deref() {
                    Ok("0") => "completed",
                    Ok(_) => "failed",
                    Err(_) => "interrupted",
                },
            }
            .into());
        }
        let state = text(run(
            Command::new("systemctl").args(["show", &self.unit(), "-p", "ActiveState", "--value"]),
            &[],
        )?)?;
        Ok(match state.trim() {
            active @ ("active" | "activating" | "deactivating") => active,
            _ => match fs::read_to_string(self.path().join("exit")).as_deref() {
                Ok("0") => "completed",
                Ok(_) => "failed",
                Err(_) => "interrupted",
            },
        }
        .to_owned())
    }
    fn log(&self) -> Result<()> {
        let cmd = fs::read_to_string(self.path().join("command"))?;
        let tool = if cmd.starts_with("fleet ") {
            "deploy"
        } else {
            "backup"
        };
        let cursor = self.path().join(format!("cursor-{}", random(8)?));
        let result = (|| loop {
            let status = self.state()?;
            require(
                Command::new("journalctl")
                    .args([
                        "-b",
                        "-u",
                        &self.unit(),
                        "--no-pager",
                        "-o",
                        "cat",
                        &format!("--cursor-file={}", cursor.display()),
                    ])
                    .status()?
                    .success(),
                "Cannot read job log",
            )?;
            match status.as_str() {
                "completed" => return Ok(()),
                "failed" | "interrupted" => {
                    return Err(format!(
                        "Job {} {status}. Inspect {tool} status before retrying.",
                        self.0
                    )
                    .into())
                }
                _ => std::thread::sleep(Duration::from_secs(1)),
            }
        })();
        let _ = fs::remove_file(cursor);
        result
    }
    fn worker(&self) -> Result<()> {
        let path = self.path();
        let cmd = fs::read_to_string(path.join("command"))?;
        // The worker has no other threads yet. Children inherit only a host-chosen directory.
        std::env::set_var("BACKUP_PROGRESS_DIR", &path);
        let _ = self.persist("interrupted");
        let args: Vec<_> = cmd.split_whitespace().collect();
        let code = match validate(&args)? {
            Operation::Deployment if args[1] == "upgrade" => deployment::batch(&path)?,
            Operation::Job => {
                let mut c = runner();
                c.args(runner_args(&args));
                if args[0] == "run" {
                    c.arg("--yes");
                }
                c.arg("--wait")
                    .env("BACKUP_CANCEL_FILE", path.join("cancel"))
                    .status()?
                    .code()
                    .unwrap_or(1)
            }
            _ => return Err("Invalid job".into()),
        };
        fs::write(path.join("exit"), code.to_string())?;
        if let Err(err) = self.persist(if code == 0 { "completed" } else { "failed" }) {
            eprintln!("Job summary unavailable: {err}");
        }
        require(code == 0, "Job failed")
    }
    fn cancel(&self) -> Result<()> {
        require(
            !self.path().join("schedule").exists(),
            "Scheduled captures cannot be cancelled from the console.",
        )?;
        let cmd =
            fs::read_to_string(self.path().join("command")).map_err(|_| "Unknown job this boot")?;
        require(
            !cmd.starts_with("fleet "),
            "Use deploy follow for deployments and backup follow for backups.",
        )?;

        require(
            matches!(self.state()?.as_str(), "active" | "activating"),
            "Job is no longer running",
        )?;
        if cmd.split_whitespace().next() == Some("verify") {
            run(Command::new("systemctl").args(["stop", &self.unit()]), &[])?;
        } else {
            fs::write(self.path().join("cancel"), [])?;
            println!("Cancellation requested. In-flight uploads finish. No guest is interrupted.")
        }
        Ok(())
    }
}
pub(crate) fn launch(args: &[&str], review: Option<Value>) -> Result<()> {
    let cmd: Vec<_> = args.iter().copied().filter(|v| *v != "--detach").collect();
    if cmd[0] == "run" {
        require(io::stdin().is_terminal(), "Interactive approval required")?;
        approve(&format!(
            "Back up {}{}? Running guests briefly stop.",
            cmd[1..]
                .iter()
                .find(|v| !v.starts_with('-'))
                .unwrap_or(&"all production services"),
            if cmd.contains(&"--full") {
                " with full readback"
            } else {
                ""
            }
        ))?;
    }
    let id = random(8)?;
    let job = Job(&id);
    let dir = job.path();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(JOBS)?;
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    fs::write(dir.join("command"), cmd.join(" "))?;
    if let Some(plan) = review {
        save(&dir.join("review"), &plan)?
    }
    require(
        Command::new("systemd-run")
            .args([
                "--quiet",
                &format!("--unit={}", job.unit()),
                "--property=Type=exec",
                "--property=UMask=0077",
                "--property=TimeoutStopSec=90s",
                BIN,
                "_worker",
                &id,
            ])
            .status()?
            .success(),
        "Cannot start job",
    )?;
    let tool = if cmd[0] == "fleet" {
        "deploy"
    } else {
        "backup"
    };
    println!("Job {id}   {tool} follow {id}");
    io::stdout().flush()?;
    if !args.contains(&"--detach") {
        job.follow(None)?
    }
    Ok(())
}
pub fn main(argv: &[String]) -> Result<()> {
    use Operation::*;
    let a = argv.iter().map(String::as_str).collect::<Vec<_>>();
    let root = unsafe { libc::geteuid() } == 0;
    let (args, remote) = match a.as_slice() {
        [] | ["--help"] => {
            print!("{HELP}");
            return Ok(());
        }
        ["fleet"] | ["fleet", "--help"] => {
            print!("{DEPLOY}");
            return Ok(());
        }
        ["_kafka", uid, fp, host, work] if root => {
            return deployment::kafka::install(uid, fp, host, Path::new(work))
        }
        ["_github", uid, fp, host] if root => {
            return deployment::kafka::github_install(uid, fp, host)
        }
        ["_observer", n, uid, fp] if root => {
            return deployment::kafka::observer_install(n, uid, fp)
        }
        ["_rotate-kafka"] if root => return deployment::kafka::rotate(true),
        ["_bootstrap", n] if root => return deployment::receive_admin(name(n)?),
        ["_setup", n, uid, fp] | ["_setup", n, uid, fp, _] if root => {
            return deployment::configure(name(n)?, uid, hexid(fp, 64)?, a.get(4).copied())
        }
        ["_machine", tail @ ..] if root => return machine::internal(tail),
        ["_worker", id] if root => return self::Job(hexid(id, 16)?).worker(),
        [mode @ ("_remote" | "_plain" | "_mono"), host, tail @ ..] => {
            if matches!(
                tail,
                ["fleet", "setup", "kafka", "scram" | "github"] | ["fleet", "setup", _, "kafka"]
            ) {
                require(
                    host.contains(':'),
                    "Kafka enrollment requires a pinned machine",
                )?;
            }
            let host = if let Some((logical, id)) = host.split_once(':') {
                require(
                    fs::read_to_string("/etc/machine-id")?.trim() == hexid(id, 32)?,
                    "Unexpected host machine ID",
                )?;
                logical
            } else {
                *host
            };
            if *mode == "_plain" {
                std::env::set_var("BACKUP_PLAIN", "1");
            }
            if *mode == "_mono" {
                std::env::set_var("NO_COLOR", "1");
            }
            require(
                fs::read_to_string("/proc/sys/kernel/hostname")?
                    .trim()
                    .split('.')
                    .next()
                    == Some(name(host)?),
                "Wrong logical host",
            )?;
            (tail, true)
        }
        args => (args, false),
    };
    if !remote {
        match args {
            [verb @ ("inventory" | "audit" | "enroll" | "init" | "profile" | "check-profile" | "evidence" | "revoke-writer" | "rotate-writer" | "compact" | "recover-host" | "--profile"), ..] =>
                return Err(format!("Run backup {verb} on your trusted workstation with 1Password. For host-side checks use backup doctor.").into()),
            ["fleet","setup","kafka","scram" | "github"] | ["fleet","setup",_,"kafka"] | ["fleet", "host", "setup", ..] | ["fleet", "create", ..] | ["fleet","setup",_, "--admin"] =>
                return Err("Start this deploy command on your trusted workstation.".into()),
            _ => {}
        }
    }
    let op = validate(args)?;
    if !root {
        return Err(Command::new("/run/wrappers/bin/sudo")
            .arg(BIN)
            .args(argv)
            .exec()
            .into());
    }
    if let ["fleet", "host", action @ ..] = args {
        return machine::execute(action);
    }
    let mut c = runner();
    let tail = &args[1..];
    match op {
        Jobs(fleet) => return dashboard::jobs(fleet, args.last() == Some(&"--json")),
        Follow(fleet) => {
            let parts = &tail[usize::from(fleet)..];
            return self::Job(&dashboard::resolve(parts[0], fleet)?).follow(parts.get(1).copied());
        }
        Cancel => return self::Job(&dashboard::resolve(tail[0], false)?).cancel(),
        Deployment => return deployment::host(tail, remote),
        Job => return launch(args, None),
        Approval => {
            require(
                remote,
                "Start this operation with backup on your trusted workstation.",
            )?;
            c.env("BACKUP_CONSOLE", "1");
        }
        Restore => {
            c.args(["restore", "prod"]);
            if tail.len() >= 3 && tail[2] != "--plan" {
                c.args(&tail[..2]).arg("--service-id").args(&tail[2..]);
            } else {
                c.args(tail);
            }
            return Err(c.exec().into());
        }
        Forward => {}
    }
    if args[0] == "deploy" {
        c = Command::new(DEPLOY_BIN);
        c.args([tail[0], "prod"]).args(&tail[1..]);
        if op == Approval {
            c.env("BACKUP_CONSOLE", "1");
        }
    } else {
        if let ["onboard", service, "--initial"] = args {
            c.env("BACKUP_INITIAL_AUDIT", "1")
                .args(["onboard", service]);
        } else {
            c.args(runner_args(args));
        }
    }
    Err(c.exec().into())
}
