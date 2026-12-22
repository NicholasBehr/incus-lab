"""Interrupt actual encrypted Borg checks inside a dedicated disposable Linux VM."""
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import subprocess
import tempfile
import time

LOCK = Path("/var/lib/incus-backup/journals/.lock")


def until(check, timeout=15):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        value = check()
        if value:
            return value
        time.sleep(.02)
    raise RuntimeError(f"Timed out waiting for {check}")


def children(pid):
    path = Path(f"/proc/{pid}/task/{pid}/children")
    try:
        return [int(p) for p in path.read_text().split()]
    except FileNotFoundError:
        return []


def transport(borg):
    # Borg can briefly launch other helpers before the long-lived SSH client.
    for pid in children(borg):
        try:
            if Path(f"/proc/{pid}/comm").read_text().strip() == "ssh":
                return pid
        except FileNotFoundError:
            continue
    return None


def locked():
    with LOCK.open() as fd:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False


def interrupt(sig):
    with subprocess.Popen(["backup-guests", "verify"], stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True, start_new_session=True) as owner:
        guard, = until(lambda: children(owner.pid))
        borg, = until(lambda: children(guard))
        ssh = until(lambda: transport(borg))
        until(lambda: Path("repo/lock.exclusive").exists())
        until(lambda: int(Path(f"/proc/{borg}/io").read_text().split()[1]) > 32_000_000)
        assert locked()
        if sig == signal.SIGKILL:
            # Make it impossible for the child to exit on SIGTERM. While
            # cleanup escalates the host lock must outlive the dead owner.
            os.kill(borg, signal.SIGSTOP)
        if sig == signal.SIGINT:
            os.killpg(owner.pid, sig)
        else:
            owner.send_signal(sig)
        assert owner.wait(timeout=3) == -sig
        if sig == signal.SIGKILL:
            assert locked()
        until(lambda: not locked())
        assert not Path(f"/proc/{borg}").exists()
        assert not Path(f"/proc/{ssh}").exists()
        until(lambda: not Path("repo/lock.exclusive").exists())
        assert "repository data verified" not in owner.stdout.read()
    subprocess.run(["borg", "list", "--short", os.environ["BORG_REPO"]],
                   check=True, stdout=subprocess.DEVNULL, timeout=15)
    print("PASS", sig.name, "Borg and SSH exited, both locks released", flush=True)


def worker_interrupt():
    # On this private fixture only, interrupt the verification before the
    # compact operation. This exercises the persistent multiplexed worker.
    with subprocess.Popen(["backup-guests", "compact"], stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, start_new_session=True) as owner:
        until(lambda: Path("repo/lock.exclusive").exists())
        guard, = [p for p in children(owner.pid) if children(p)]
        worker, = [p for p in children(guard) if "python" in Path(f"/proc/{p}/comm").read_text()]
        reader, = until(lambda: children(worker))
        until(lambda: int(Path(f"/proc/{reader}/io").read_text().split()[1]) > 32_000_000)
        owner.kill()
        assert owner.wait(timeout=3) == -signal.SIGKILL
        until(lambda: not locked())
        until(lambda: not Path("repo/lock.exclusive").exists())
        for pid in (reader, worker):
            assert not Path(f"/proc/{pid}").exists()
        owner.communicate(timeout=10)
    print("PASS persistent worker interruption", flush=True)


def contention():
    with subprocess.Popen(["borg", "with-lock", os.environ["BORG_REPO"], "sleep", "14"]) as holder:
        until(lambda: Path("repo/lock.exclusive").exists())
        listing = subprocess.run(["backup-guests", "history"], capture_output=True, text=True, timeout=20)
        assert listing.returncode and "lock timeout" in listing.stderr, listing.stderr
        assert "EOF while parsing" not in listing.stderr
        assert holder.wait(timeout=20) == 0
    print("PASS repository lock diagnostics", flush=True)


def progress():
    # Pause the synthetic SSH stream long enough to require live reporting.
    master, slave = pty.openpty()
    try:
        with subprocess.Popen(["backup-guests", "verify"], text=True, stdout=subprocess.PIPE,
                              stderr=slave, start_new_session=True) as owner:
            guard, = until(lambda: children(owner.pid))
            borg, = until(lambda: children(guard))
            ssh = until(lambda: transport(borg))
            until(lambda: int(Path(f"/proc/{borg}/io").read_text().split()[1]) > 32_000_000)
            os.kill(ssh, signal.SIGSTOP)
            try:
                report = b""
                end = time.monotonic() + 22
                while b"Checking chunks" not in report and time.monotonic() < end:
                    if select.select([master], [], [], 1)[0]:
                        report += os.read(master, 8192)
                assert b"Checking chunks" in report and b"MB/s" in report and b"%" in report, report
                print(report.decode(), flush=True)
            finally:
                os.kill(ssh, signal.SIGCONT)
            output, _ = owner.communicate(timeout=60)
            assert owner.returncode == 0 and "repository data verified" in output
    finally:
        os.close(master)
        os.close(slave)
    print("PASS progress during stalled SSH transfer", flush=True)


def setup():
    for key in ("host", "client"):
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True)
    Path("known").write_text("[127.0.0.1]:2222 " + Path("host.pub").read_text())
    Path("authorized").write_text(
        f'restrict,command="{shutil.which("borg")} serve --restrict-to-path {Path.cwd()}/repo" '
        + Path("client.pub").read_text())
    Path("sshd.conf").write_text(f"""Port 2222
ListenAddress 127.0.0.1
HostKey {Path.cwd()}/host
AuthorizedKeysFile {Path.cwd()}/authorized
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM yes
PermitRootLogin prohibit-password
PidFile {Path.cwd()}/pid
""")
    return subprocess.Popen([shutil.which("sshd"), "-D", "-f", str(Path.cwd() / "sshd.conf"),
                             "-E", str(Path.cwd() / "ssh.log")])


def run():
    directory = Path.cwd()
    os.environ.update(BORG_REPO=f"ssh://root@127.0.0.1:2222{directory}/repo",
                      BORG_RSH=f"ssh -F /dev/null -i {directory}/client -o BatchMode=yes "
                               f"-o IdentitiesOnly=yes -o StrictHostKeyChecking=yes "
                               f"-o UserKnownHostsFile={directory}/known",
                      BORG_BASE_DIR=str(directory/"cache"), BORG_PASSPHRASE="synthetic-only")
    server = setup()
    try:
        until(lambda: Path("pid").exists())
        subprocess.run(["borg", "init", "-e", "repokey-blake2", os.environ["BORG_REPO"]], check=True)
        with open("fixture", "wb") as data:
            for _ in range(256):
                data.write(os.urandom(1024**2))
        subprocess.run(["borg", "create", "--compression", "none", os.environ["BORG_REPO"]+"::sample",
                        "fixture"], check=True)
        for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGKILL):
            interrupt(sig)
        worker_interrupt()
        contention()
        progress()
        check = subprocess.run(["backup-guests", "verify"], text=True, capture_output=True, timeout=120)
        print(check.stderr, flush=True)
        assert check.returncode == 0 and "repository data verified" in check.stdout
        assert "MB received" in check.stderr and "MB/s" in check.stderr
        assert re.search(r"([1-9][0-9]*)/\1 chunks", check.stderr)
        assert "1/1 archives" in check.stderr and "MB/s average" in check.stderr
        assert "ssh://" not in check.stderr
    finally:
        server.terminate()
        server.wait(timeout=10)


if __name__ == "__main__":
    if (not __debug__ or os.geteuid() or not Path("/run/synthetic-supervision-lab").is_file()
            or Path("/etc/backup-guests-instances.json").exists()
            or any(name.startswith("BORG_") for name in os.environ)):
        raise SystemExit("Run only in the dedicated synthetic supervision VM")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir="/root") as directory:
        os.chdir(directory)
        run()
