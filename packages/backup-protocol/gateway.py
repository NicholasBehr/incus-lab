"""Closed command grammar shared by the workstation and privileged host."""
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).parent))
from protocol import Refused, entrypoint, hexid, name, require, match

BIN = "/run/current-system/sw/bin/"
RUNNER = os.environ.get("BACKUP_HOST_RUNNER", BIN + "backup-guests")
JOBS = Path("/run/backup-jobs")
HELP = """backup  •  Production guest backups

On the host or workstation
  status [NAME] [--details | --json]     health [NAME] [--json]
  doctor [NAME] [--json]                 history [NAME] [--latest | --verify] [--details | --json]
  run [NAME] [--plan | --detach]         verify [NAME] [--compare] [--detach]
  prune [NAME] [--plan]                  migration status [NAME]
  jobs                                  follow JOB    cancel JOB
  restore NAME ARCHIVE SERVICE_ID [--plan]

On a trusted workstation
  init [PROFILE]                         check-profile [PROFILE]
  enroll NAME [--plan]                   deploy create NAME IMAGE [--plan]
  deploy resume NAME                     rotate-writer NAME
  inventory [SERVICE_ID]                 maintenance [--plan]
  audit NAME_OR_ID                       revoked NAME_OR_ID
  compact NAME_OR_ID EVIDENCE_DIRECTORY  recover-host [--plan]
  evidence export|import ID DIRECTORY    profile escrow

Use --profile FILE before the command to select a different workstation profile.
Run and verify continue on the host after disconnect. Follow shows the job log.
Enroll includes the first backup. Running guests briefly stop for capture.
Interrupted maintenance requires inspection before releasing the lifecycle lock."""


def validate(args):
    require(args, HELP)
    action, *rest = args
    flags = {"run": {"--plan", "--detach"}, "verify": {"--compare", "--detach"},
             "history": {"--latest", "--verify", "--details", "--json"},
             "status": {"--details", "--json"}, "health": {"--json"},
             "doctor": {"--json"}, "prune": {"--plan"}}
    if action in flags:
        options = [x for x in rest if x.startswith("-")]
        targets = [name(x) for x in rest if not x.startswith("-")]
        require(len(targets) <= 1 and len(set(options)) == len(options)
                and set(options) <= flags[action] and not any(
                    pair <= set(options) for pair in ({"--details","--json"},
                    {"--plan","--detach"}, {"--latest","--verify"})), HELP)
    elif action in ("follow", "cancel") and len(rest) == 1:
        hexid(rest[0], 16)
    elif action == "jobs" and not rest:
        return
    elif action == "migration" and rest[:1] == ["status"] and len(rest) <= 2:
        if len(rest) == 2:
            name(rest[1])
    elif action == "onboard" and rest and rest[1:] in ([], ["--plan"]):
        name(rest[0])
    elif action == "rotate-writer" and len(rest) == 1:
        name(rest[0])
    elif action == "maintenance" and len(rest) == 2 and rest[0] in ("audit","revoked","compact"):
        hexid(rest[1], 32)
    elif action == "recover-host" and len(rest) == 3:
        name(rest[0])
        hexid(rest[1], 32)
        hexid(rest[2])
    elif action == "restore" and len(rest) >= 3 and rest[3:] in ([], ["--plan"]):
        name(rest[0])
        match(r"[A-Za-z0-9_-]+--prod--" + re.escape(rest[0]) + r"--backup-guests-[0-9]+-[0-9]+", rest[1])
        hexid(rest[2], 32)
    elif action == "deploy" and len(rest) >= 2:
        name(rest[1])
        if rest[0] == "create" and len(rest) >= 3 and rest[3:] in ([], ["--plan"]):
            match(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", rest[2])
        else:
            require(rest[0] == "resume" and len(rest) == 2, HELP)
    else:
        raise Refused(HELP)


def unit(job):
    return "backup-console-" + hexid(job, 16) + ".service"


def state(job):
    result = subprocess.run(["systemctl", "show", unit(job), "-p", "ActiveState", "--value"],
                            stdout=subprocess.PIPE, check=True, text=True).stdout.strip()
    if result in ("active", "activating", "deactivating"):
        return result
    path = JOBS / job / "exit"
    return ("completed" if path.read_text() == "0" else "failed") if path.exists() else "interrupted"


def follow(job):
    # systemd keeps the job independent of the SSH connection. Drain remaining
    # journal entries after exit, even for commands shorter than our poll period.
    cursor = JOBS / job / ("cursor-" + secrets.token_hex(8))
    try:
        while True:
            status = state(job)
            subprocess.run(["journalctl", "-b", "-u", unit(job), "--no-pager", "-o", "cat",
                            "--cursor-file=" + str(cursor)], check=True)
            if status in ("completed", "failed", "interrupted"):
                require(status == "completed", f"Job {job} {status}. Inspect backup status before retrying.")
                return
            time.sleep(1)
    finally:
        cursor.unlink(missing_ok=True)


def launch(args):
    action = args[0]
    command = [x for x in args if x != "--detach"]
    if action == "run":
        target = command[1] if len(command) > 1 else "all production services"
        require(sys.stdin.isatty() and input(f"Back up {target}? Running guests briefly stop. [y/N] ").strip().lower()
                in ("y","yes"), "Cancelled.")
    job = secrets.token_hex(8)
    path = JOBS / job
    path.mkdir(mode=0o700, parents=True)
    (path / "command").write_text(" ".join(command))
    subprocess.run(["systemd-run", "--quiet", "--unit=" + unit(job), "--property=Type=exec",
                    "--property=UMask=0077", "--property=TimeoutStopSec=90s",
                    BIN + "backup", "_worker", job], check=True)
    print(f"Job {job}   backup follow {job}", flush=True)
    if "--detach" not in args:
        follow(job)


def worker(job):
    path = JOBS / hexid(job, 16)
    args = (path / "command").read_text().split()
    validate(args)
    require(args[0] in ("run","verify") and "--plan" not in args, "Invalid job")
    if args[0] == "run":
        args.append("--yes")
    os.environ["BACKUP_CANCEL_FILE"] = str(path / "cancel")
    code = subprocess.call([RUNNER, *args, "--wait"])
    (path / "exit").write_text(str(code))
    sys.exit(code)


def gateway(args):
    if not args or args == ["--help"]:
        return print(HELP)
    if args[0] == "_worker" and len(args) == 2 and os.geteuid() == 0:
        return worker(args[1])
    remote = args[0] == "_remote"
    if remote:
        require(len(args) >= 3 and name(args[1]) == os.uname().nodename.split(".")[0],
                "Wrong logical host")
        args = args[2:]
    validate(args)
    action, *rest = args
    if os.geteuid() != 0:
        os.execv("/run/wrappers/bin/sudo", ["sudo", BIN + "backup", *sys.argv[1:]])
    if action == "jobs":
        print("JOB               STATE          COMMAND   (this boot)")
        for path in sorted(JOBS.glob("*/command"), key=lambda p: p.stat().st_mtime, reverse=True):
            job = path.parent.name
            print(f"{job}  {state(job):13}  {path.read_text()}")
        return
    if action in ("follow","cancel"):
        job = rest[0]
        path = JOBS / job
        require((path / "command").is_file(), "Unknown job this boot")
        if action == "follow":
            return follow(job)
        require(state(job) in ("active","activating"), "Job is no longer running")
        if (path / "command").read_text().split()[0] == "verify":
            subprocess.run(["systemctl","stop",unit(job)], check=True)
        else:
            (path / "cancel").touch()
            print("Cancellation requested. In-flight uploads finish. No guest is interrupted.")
        return
    if action in ("run","verify") and "--plan" not in args:
        return launch(args)
    if action in ("onboard","deploy","rotate-writer","recover-host","maintenance") and "--plan" not in args:
        require(remote, "Start this operation with backup on your trusted workstation.")
        os.environ["BACKUP_CONSOLE"] = "1"
    binary = RUNNER
    if action == "deploy":
        binary = BIN + "deploy-guest"
        args = [rest[0], "prod", *rest[1:]]
    elif action == "restore":
        args = ["restore","prod",*rest[:2],"--service-id",*rest[2:]]
    os.execv(binary, [binary, *args])


if __name__ == "__main__":
    entrypoint(lambda: gateway(sys.argv[1:]))
