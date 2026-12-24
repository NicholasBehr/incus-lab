use crate::protocol::*;
pub const HELP: &str = include_str!("gateway.txt");
pub const DEPLOY: &str = include_str!("deployment.txt");
pub const BIN: &str = "/run/current-system/sw/bin/backup";

#[derive(PartialEq, Debug)]
pub enum Operation {
    Forward,
    Job,
    Approval,
    Deployment,
    Jobs(bool),
    Follow(bool),
    Cancel,
    Restore,
}
pub fn version(v: &str) -> Result<[u64; 3]> {
    valid(
        r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)",
        v,
    )?;
    let mut parts = v.split('.');
    Ok([
        parts.next().unwrap().parse()?,
        parts.next().unwrap().parse()?,
        parts.next().unwrap().parse()?,
    ])
}
fn fleet(args: &[&str]) -> Result<Operation> {
    if let ["host", command, args @ ..] = args {
        match (*command, args) {
            ("doctor" | "pending" | "generations" | "setup" | "pause" | "resume", []) => {}
            ("upgrade", [] | ["--plan"] | ["--trial"] | ["--trial", "--plan"]) => {}
            ("setup" | "upgrade", [rev])
            | ("upgrade", [rev, "--plan" | "--trial"] | [rev, "--trial", "--plan"]) => {
                valid("[0-9a-f]{40}([0-9a-f]{24})?", rev)?;
            }
            ("rollback", [generation] | [generation, "--plan"]) => {
                valid("[1-9][0-9]{0,9}", generation)?
            }
            ("confirm" | "expire" | "reboot", [id]) => {
                hexid(id, 32)?;
            }
            _ => return Err(DEPLOY.into()),
        }
        return Ok(Operation::Deployment);
    }
    let (&action, mut tail) = args.split_first().ok_or(DEPLOY)?;
    if matches!(
        (action, tail.last().copied()),
        ("status", Some("--json" | "--details"))
            | ("images", Some("--json"))
            | ("upgrade", Some("--plan" | "--detach"))
            | ("remove" | "cancel-reservation", Some("--plan"))
    ) {
        tail = &tail[..tail.len() - 1];
    }
    match (action, tail) {
        ("status" | "images" | "sync", []) | ("upgrade", ["--all"]) => {}
        ("jobs", [] | ["--json"]) => return Ok(Operation::Jobs(true)),
        ("follow", [id] | [id, "--log" | "--json"]) => {
            valid("[0-9a-f]{6,16}", id)?;
            return Ok(Operation::Follow(true));
        }
        ("import", [id] | [id, _]) => {
            valid("[0-9]{1,24}", id)?;
            if let Some(kind) = tail.get(1) {
                name(kind)?;
            }
        }
        ("upgrade", [n, v]) => {
            name(n)?;
            version(v)?;
        }
        ("remove", [n, id]) => {
            name(n)?;
            hexid(id, 32)?;
        }
        ("remove", [n]) => {
            name(n)?;
            require(
                args.last() == Some(&"--plan"),
                "Start removal on the workstation.",
            )?
        }
        ("setup", [n, key]) => {
            name(n)?;
            name(key)?;
        }
        (
            "health" | "setup" | "resume" | "bootstrap" | "cancel-reservation" | "status"
            | "images" | "upgrade",
            [n],
        ) => {
            name(n)?;
        }
        _ => return Err(DEPLOY.into()),
    }
    Ok(Operation::Deployment)
}
pub fn validate(args: &[&str]) -> Result<Operation> {
    use Operation::*;
    let (&action, tail) = args.split_first().ok_or(HELP)?;
    match (action, tail) {
        ("fleet", _) => fleet(tail),
        ("run" | "verify" | "history" | "status" | "health" | "doctor" | "prune", _) => {
            let mut target = None;
            for (i, &arg) in tail.iter().enumerate() {
                if !arg.starts_with('-') {
                    require(target.replace(name(arg)?).is_none(), HELP)?;
                    continue;
                }
                require(
                    !tail[..i].contains(&arg)
                        && matches!(
                            (action, arg),
                            ("run" | "prune", "--plan")
                                | ("run", "--full")
                                | ("run" | "verify", "--detach")
                                | ("verify", "--compare")
                                | ("history", "--latest" | "--verify")
                                | ("history" | "status", "--details")
                                | ("history" | "status" | "doctor" | "health", "--json")
                        ),
                    HELP,
                )?;
            }
            for (a, b) in [
                ("--plan", "--detach"),
                ("--details", "--json"),
                ("--latest", "--verify"),
            ] {
                require(!tail.contains(&a) || !tail.contains(&b), HELP)?
            }
            Ok(
                if matches!(action, "run" | "verify") && !tail.contains(&"--plan") {
                    Job
                } else {
                    Forward
                },
            )
        }
        ("jobs", [] | ["--json"]) => Ok(Jobs(false)),
        ("follow" | "cancel", [id]) | ("follow", [id, "--log" | "--json"]) => {
            valid("[0-9a-f]{6,16}", id)?;
            Ok(if action == "follow" {
                Follow(false)
            } else {
                Cancel
            })
        }
        ("migration", ["status"]) => Ok(Forward),
        ("migration", ["status", n]) | ("onboard", [n, "--plan"]) => {
            name(n)?;
            Ok(Forward)
        }
        ("onboard", [n, "--initial"])
        | ("onboard" | "rotate-writer", [n])
        | ("deploy", ["resume", n]) => {
            name(n)?;
            Ok(Approval)
        }
        ("maintenance", ["audit" | "revoked" | "compact", id]) => {
            hexid(id, 32)?;
            Ok(Approval)
        }
        ("recover-host", [n, id, archive]) => {
            name(n)?;
            hexid(id, 32)?;
            hexid(archive, 64)?;
            Ok(Approval)
        }
        ("restore", [n] | [n, "--list" | "--plan" | "--latest"] | [n, "--latest", "--plan"]) => {
            name(n)?;
            Ok(Restore)
        }
        ("restore", [n, p] | [n, p, "--plan"]) => {
            name(n)?;
            valid("(?:pre-upgrade|pre-rollback|backup-guests)-[0-9-]+", p)?;
            Ok(Restore)
        }
        ("restore", [n, p, id] | [n, p, id, "--plan"]) => {
            name(n)?;
            hexid(id, 32)?;
            valid(
                &format!("[A-Za-z0-9_-]+--prod--{n}--backup-guests-[0-9]+-[0-9]+"),
                p,
            )?;
            Ok(Restore)
        }
        ("deploy", ["create", n, image, "--plan", "--json"]) => {
            name(n)?;
            hexid(image, 64)?;
            Ok(Forward)
        }
        ("deploy", ["create", n, image] | ["create", n, image, "--plan"]) => {
            name(n)?;
            valid("[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", image)?;
            Ok(if tail.len() == 4 { Forward } else { Approval })
        }
        _ => Err(HELP.into()),
    }
}

pub(crate) struct Terminal(libc::termios);
impl Terminal {
    pub fn enter(raw: bool) -> Result<Self> {
        // SAFETY: tcgetattr initializes the struct on success. Only operate on stdin.
        unsafe {
            let mut buf = std::mem::MaybeUninit::uninit();
            if libc::tcgetattr(0, buf.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error().into());
            }
            let saved = buf.assume_init();
            let mut mode = saved;
            if raw {
                libc::cfmakeraw(&mut mode)
            } else {
                mode.c_lflag &= !libc::ECHO;
            }
            if libc::tcsetattr(0, libc::TCSAFLUSH, &mode) != 0 {
                return Err(io::Error::last_os_error().into());
            }
            Ok(Self(saved))
        }
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(0, libc::TCSADRAIN, &self.0);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_grammar() {
        for line in [
            "fleet host resume all",
            "fleet host upgrade --trial --trial",
            "fleet host setup --trial",
            "run --detach --plan",
            "status --json --details",
            "run --detach --detach",
            "run --full --full",
            "run --incremental",
            "verify --full",
            "run a;b",
            "fleet upgrade --all 1.0.0",
            "fleet remove a",
            "fleet setup x --admin",
            "_worker abc",
            "restore a b",
            "deploy create service ../x",
            "fleet upgrade a 01.0.0",
            "history --latest --verify",
        ] {
            assert!(
                validate(&line.split_whitespace().collect::<Vec<_>>()).is_err(),
                "{line}"
            )
        }
        for line in [
            "fleet host setup",
            "fleet host pause",
            "fleet host resume",
            "fleet host upgrade --trial",
            "fleet host upgrade --trial --plan",
            "verify a --compare --detach",
            "run a --full --detach",
            "run --full --plan",
            "fleet upgrade --all --plan",
            "deploy create n n-latest",
            "restore n --latest --plan",
            "restore n --list",
            "restore n pre-upgrade-123",
            "fleet setup a tailscale",
            "onboard a",
        ] {
            validate(&line.split_whitespace().collect::<Vec<_>>()).unwrap();
        }
    }
}
