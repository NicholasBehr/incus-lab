"""Disposable VM only. Synthetic Incus API and real encrypted Borg over loopback SSH."""
import fcntl
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import shutil
import signal
import socketserver
import subprocess
import threading
import time

ROOT = Path("/root/fleet")
API = Path("/var/lib/incus/unix.socket")
CONFIG = Path("/etc/backup-guests-instances.json")
DEPLOY = Path("/etc/deploy-guest.json")
CREDENTIALS = Path("/var/lib/incus-backup-credentials")
REGISTRY = Path("/var/lib/incus-backup/instances")
SERVICES = ("alpha", "beta", "gamma")
IMAGE = "a" * 64


def run(*cmd, **kw):
    return subprocess.run(cmd, check=True, stdout=subprocess.PIPE, text=True, timeout=90, **kw).stdout.strip()


def wait_for(test):
    end = time.monotonic() + 30
    while time.monotonic() < end:
        if result := test():
            return result
        time.sleep(.02)
    raise TimeoutError(test)


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/1.0/instances?"):
            value = [dict(name=n, project="prod", type="container", status="Stopped", ephemeral=False,
                          expanded_config={"volatile.uuid": n, "volatile.base_image": IMAGE,
                                           "user.service.revision": revision, "user.service.kind": "synthetic"},
                          expanded_devices={"root": dict(type="disk", path="/", pool="fast"),
                                            "persist": dict(type="disk", path="/persist", pool="fast", source=n+"-persist")})
                     for n in SERVICES]
        elif self.path.startswith("/1.0/images/"):
            value = dict(fingerprint=IMAGE, properties={"user.service.kind": "synthetic",
                         "user.service.revision": revision, "user.service.repository": "lab/synthetic"})
        elif self.path == "/1.0/storage-pools/fast":
            value = dict(name="fast", driver="zfs", config={})
        elif self.path == "/1.0/storage-pools/fast/resources":
            value = dict(space=dict(total=2**32, used=0))
        elif self.path.startswith("/1.0/storage-pools/fast/volumes/custom/"):
            source = self.path.split("?")[0].split("/")[-1]
            value = dict(name=source, type="custom", project="prod", config={}, content_type="filesystem",
                         used_by=["/1.0/instances/"+source.removesuffix("-persist")+"?project=prod"])
        elif self.path.startswith("/1.0/storage-pools?"):
            value = []
        else:
            raise ValueError(self.path)
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(dict(type="sync", status_code=200, metadata=value)).encode())

    def log_message(self, *args):
        pass


def prepare():
    ROOT.mkdir()
    checkout = Path("/var/tmp/fleet-checkout")
    target = checkout / "guests/synthetic/deployment.nix"
    target.parent.mkdir(parents=True)
    shutil.copyfile("/root/deployment.nix", target)
    run("chown", "-R", "nobody", checkout)
    git = ["runuser", "-u", "nobody", "--", "git", "-C", checkout]
    run(*git, "init", "-q")
    run(*git, "add", ".")
    run(*git, "-c", "user.name=Lab", "-c", "user.email=lab@example.invalid", "commit", "-qm", "fixture")
    DEPLOY.write_text(json.dumps(dict(checkout=str(checkout), repository="lab/synthetic", fetch_user="nobody")))
    CONFIG.write_text(json.dumps(dict(workers=1, verificationWorkers=2, incremental=False, bbr=False,
                                     windows=dict(night="03:15", morning="09:15", afternoon="15:15", evening="21:15"))))
    API.parent.mkdir(exist_ok=True)
    REGISTRY.mkdir(parents=True)
    run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", ROOT/"host")
    (ROOT/"sshd.conf").write_text(f"""Port 23
ListenAddress 127.0.0.1
HostKey {ROOT}/host
AuthorizedKeysFile {ROOT}/authorized
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM yes
PermitRootLogin prohibit-password
PidFile {ROOT}/pid
""")
    (ROOT/"fixture").write_bytes(os.urandom(64*1024**2))
    for index, name in enumerate(SERVICES, 1):
        sid = str(index)*32
        directory = CREDENTIALS/sid
        directory.mkdir(parents=True)
        path = Path("/root/borg") / (name+"-"+sid[:12])
        path.parent.mkdir(exist_ok=True)
        run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", directory/"ssh-key")
        (directory/"known-hosts").write_text("[127.0.0.1]:23 " + (ROOT/"host.pub").read_text())
        (directory/"passphrase").write_text(name+"-synthetic\n")
        with (ROOT/"authorized").open("a") as f:
            f.write(f'restrict,command="{shutil.which("borg")} serve --restrict-to-repository {path}" '
                    + (directory/"ssh-key.pub").read_text())
        env = dict(os.environ, BORG_PASSPHRASE=name+"-synthetic", BORG_BASE_DIR=str(ROOT/"seed"))
        run("borg", "init", "-e", "repokey-blake2", path, env=env)
        run("borg", "create", "--compression", "none", str(path)+"::fixture", "fixture", env=env, cwd=ROOT)
        repo = json.loads(run("borg", "list", "--json", path, env=env))["repository"]["id"]
        (REGISTRY/(sid+".json")).write_text(json.dumps(dict(schema=1, name=name, id=sid, uuid=name, kind="synthetic",
            volumes=[["/persist", "fast", name+"-persist"]], repo=repo, endpoint="root@127.0.0.1", retired=False)))


def pause(runner, stopped):
    for path in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            args = path.read_bytes().split(b"\0")
            if b"--verify-data" in args and any(a.endswith(b"-borg_read.py") for a in args):
                pid = int(path.parent.name)
                guard = int((path.parent/"stat").read_text().split()[3])
                if int(Path(f"/proc/{guard}/stat").read_text().split()[3]) != runner.pid:
                    continue
                os.kill(pid, signal.SIGSTOP)
                stopped.add(pid)
        except (FileNotFoundError, ProcessLookupError):
            pass
    assert runner.poll() is None, (ROOT/"progress").read_text()
    return len(stopped) >= 2


def available(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False
    finally:
        os.close(fd)


def interrupted():
    locks = [CREDENTIALS/(digit*32) for digit in "12"] + [Path("/var/lib/incus-backup/journals/.lock")]
    with subprocess.Popen(["backup-guests", "verify"]) as runner:
        stopped = set()
        try:
            wait_for(lambda: pause(runner, stopped))
        finally:
            runner.kill()
            runner.wait(timeout=5)
        assert not any(available(lock) for lock in locks)
        assert available(CREDENTIALS/("3"*32))
        wait_for(lambda: all(available(lock) for lock in locks))
        assert all(not Path(f"/proc/{pid}").exists() for pid in stopped)
    print("PASS two interrupted workers keep independent locks through cleanup")


def checks():
    # Pause both workers at their native check. The remaining job must queue.
    with (ROOT/"progress").open("w") as logfile, subprocess.Popen(
            ["backup-guests", "verify"], text=True, stdout=subprocess.PIPE, stderr=logfile) as runner:
        stopped = set()
        try:
            wait_for(lambda: pause(runner, stopped))
            assert len(stopped) == 2
            busy = subprocess.run(["backup-guests", "verify", "alpha"], capture_output=True, timeout=10)
            assert busy.returncode and b"repository busy" in busy.stderr, busy
            assert "gamma" in run("backup-guests", "run", "gamma", "--plan")
            assert "repository data verified" in run("backup-guests", "verify", "gamma")
            blocked = subprocess.run(["backup-guests", "prune", "--plan"], capture_output=True, timeout=10)
            assert blocked.returncode and b"already locked" in blocked.stderr, blocked
        finally:
            for pid in stopped:
                os.kill(pid, signal.SIGCONT)
        assert runner.wait(timeout=60) == 0, (ROOT/"progress").read_text()
    log = (ROOT/"progress").read_text()
    print(log)
    assert all(name+"  Data scan ended" in log for name in SERVICES)
    assert "3/3 finished  0 failed" in log and "MB/s average" in log
    fd = os.open(CREDENTIALS/("2"*32), os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        result = subprocess.run(["backup-guests", "verify"], capture_output=True, text=True, timeout=60)
        assert result.returncode and "beta: repository busy" in result.stderr and "3/3 finished  1 failed" in result.stderr, result
    finally:
        os.close(fd)
    rows = json.loads(run("backup-guests", "status", "--json"))["services"]
    assert [r["name"] for r in rows] == list(SERVICES)
    assert all(r["protection"] == "unbacked" for r in rows)
    assert json.loads(run("backup-guests", "history", "--json")) == []
    run("backup-guests", "prune", "--plan")
    # With a single worker the scheduler must check available repositories
    # before sleeping on a busy first one. Keep the first repository locked
    # until the last ready one finishes.
    prior = CONFIG.read_text()
    CONFIG.write_text(json.dumps(dict(json.loads(prior), verificationWorkers=1)))
    fd = os.open(CREDENTIALS/("1"*32), os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        with (ROOT/"queue").open("w") as log, subprocess.Popen(
                ["backup-guests", "verify", "--wait"], stderr=log) as queued:
            try:
                wait_for(lambda: "gamma  verified" in (ROOT/"queue").read_text())
                assert queued.poll() is None
                assert "alpha  verified" not in (ROOT/"queue").read_text()
            finally:
                fcntl.flock(fd, fcntl.LOCK_UN)
            assert queued.wait(timeout=30) == 0
    finally:
        os.close(fd)
        CONFIG.write_text(prior)
    prune = subprocess.run(["backup-guests", "prune", "--yes", "--wait"], capture_output=True,
                           text=True, timeout=90)
    assert prune.returncode == 0 and "3/3 finished  0 failed" in prune.stderr, prune
    assert prune.stderr.count("Data scan ended") == 3
    print("PASS ready repositories first with --wait, one full read per prune target")
    print("PASS bounded full checks, lock exclusion, unrelated reads, failure isolation, history and no-op prune")


if __name__ == "__main__":
    if (not __debug__ or os.geteuid() or not Path("/run/synthetic-supervision-lab").is_file()
            or any(name.startswith("BORG_") for name in os.environ) or API.exists()):
        raise SystemExit("Only run in the dedicated disposable fleet VM")
    os.umask(0o077)
    if not ROOT.exists():
        assert not any(p.exists() for p in (CONFIG, DEPLOY, CREDENTIALS, REGISTRY))
        prepare()
    revision = run("runuser", "-u", "nobody", "--", "git", "-C", "/var/tmp/fleet-checkout", "rev-parse", "HEAD")
    with socketserver.ThreadingUnixStreamServer(str(API), Handler) as api:
        threading.Thread(target=api.serve_forever, daemon=True).start()
        server = subprocess.Popen([shutil.which("sshd"), "-D", "-f", ROOT/"sshd.conf", "-E", ROOT/"ssh.log"])
        try:
            wait_for(lambda: (ROOT/"pid").exists())
            checks()
            interrupted()
        finally:
            server.terminate()
            server.wait(timeout=10)
            api.shutdown()
            API.unlink()
