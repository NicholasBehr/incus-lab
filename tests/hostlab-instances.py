"""Run last on a disposable nested backup host. Never print interactive secrets."""
import json
import os
from pathlib import Path
import pty
import re
import select
import subprocess
import sys
import tempfile
import time

runner = str(Path(sys.argv[1]).absolute())
config = Path("/etc/backup-guests-instances.json")
services = ["hostlab-app", "hostlab-db", "hostlab-stopped"]


def run(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, stdout=subprocess.PIPE, **kwargs).stdout


def server(*args, **kwargs):
    return run("incus", "exec", "borg-server", "--project", "test", "--", *args, **kwargs)


def prepare():
    assert not config.exists() and not Path("/etc/deploy-guest.json").exists()
    os.umask(0o077)
    path = Path(tempfile.mkdtemp(dir="/var/tmp"))
    definition = path / "guests/synthetic/deployment.nix"
    definition.parent.mkdir(parents=True)
    definition.write_text(Path("tests/deploy-guest-definition.nix").read_text().replace(
        "schema = 1;", '''schema = 2; backup = {
          mode = "scheduled"; windows = [ "night" "afternoon" ]; retention.last = 1;
        };'''))
    run("chown", "-R", "nobody", path)
    git = ["runuser", "-u", "nobody", "--", "git", "-C", path]
    run(*git, "init", "-q")
    run(*git, "add", ".")
    run(*git, "-c", "user.name=Lab", "-c", "user.email=lab@example.invalid", "commit", "-qm", "fixture")
    rev = run(*git, "rev-parse", "HEAD").strip()
    Path("/etc/deploy-guest.json").write_text(json.dumps(dict(
        checkout=str(path), repository="lab/synthetic", fetch_user="nobody")))
    image = json.loads(run("incus", "image", "list", "--project", "prod", "--format", "json"))
    image = next(i for i in image if any(a["name"] == "hostlab-container" for a in i["aliases"]))
    image["properties"].update({"user.service.kind": "synthetic", "user.service.revision": rev,
                                "user.service.repository": "lab/synthetic"})
    run("incus", "image", "edit", "hostlab-container", "--project", "prod", input=json.dumps(image))
    for service in services:
        run("incus", "config", "set", service, "--project", "prod", "user.service.kind=synthetic",
            "user.service.revision=" + rev)
    server("install", "-d", "-o", "borg", "-g", "borg", "-m", "700", "/home/borg/borg")
    server("/usr/sbin/sshd", "-p", "23", "-o", "PidFile=/run/sshd-benchmark.pid")
    run("modprobe", "tcp_bbr")
    config.write_text(json.dumps(dict(workers=2, incremental=True, bbr=True,
                                      windows=dict(night="03:15", morning="09:15",
                                                   afternoon="15:15", evening="21:15"))))


def enroll(name):
    pin = server("ssh-keygen", "-lf", "/etc/ssh/ssh_host_ed25519_key.pub").split()[1]
    master, slave = pty.openpty()
    child = subprocess.Popen([runner, "enroll", name], stdin=slave, stdout=slave, stderr=slave)
    os.close(slave)
    received = b""

    def until(marker):
        nonlocal received
        deadline = time.monotonic() + 60
        while marker not in received:
            if time.monotonic() >= deadline:
                raise TimeoutError(marker)
            if select.select([master], [], [], 1)[0]:
                received += os.read(master, 8192)
        data, received = received.split(marker, 1)
        return data.decode()

    def answer(value):
        os.write(master, (value + "\n").encode())

    try:
        output = until(b"USER@HOST) > ")
        # A paused wizard holds only the per-service guard. Status is
        # available and the global writer lock is free for other backups.
        import fcntl
        with Path("/var/lib/incus-backup/journals/.lock").open("r") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            status = subprocess.run([runner, "status", name], capture_output=True, text=True)
            assert status.returncode and "enrolling" in status.stdout
        duplicate = subprocess.run([runner, "enroll", name], stdin=subprocess.DEVNULL,
                                   capture_output=True, text=True)
        assert duplicate.returncode and "another enrollment" in duplicate.stderr
        path = re.search(r"^Repository +(\S+)", output, re.M)[1]
        assert re.fullmatch(rf"borg/{re.escape(name)}-[a-f0-9]{{12}}", path)
        entry, = [line for line in output.splitlines() if "ssh-ed25519" in line]
        prefix = f'restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/{path}" '
        assert re.fullmatch(re.escape(prefix) + r"ssh-ed25519 [A-Za-z0-9+/=]+", entry)
        # Debian's test login lives in /home/borg and its executable is borg.
        entry = entry.replace("borg-1.4 serve", "borg serve", 1).replace("/home/", "/home/borg/", 1)
        server("sh", "-c", 'cat >> /home/borg/.ssh/authorized_keys', input=entry + "\n")
        answer("borg@10.78.0.3")
        until(b"provider source > ")
        answer(pin)
        saved = Path("/var/lib/incus-backup-credentials")
        if not list(saved.glob(path[-12:] + "*/repository-id")):
            until(b"encrypted repository > ")
            answer("init")
        else:
            until(b"entry on the server > ")
            answer("confirm")
        until(b"1Password recovery item > ")
        answer("show")
        escrow = until(b"repository ID > ")
        repo = re.search(r"Repository ID  ([0-9a-f]{64})", escrow)[1]
        assert f"BORG_KEY {repo}" in escrow and "Passphrase  " in escrow
        answer(repo[-12:])
        assert child.wait(timeout=10) == 0
    finally:
        os.close(master)
        if child.poll() is None:
            child.kill()
            child.wait()


def reject_misrouting(name):
    directory = Path("/var/lib/incus-backup/instances")
    record = next(p for p in directory.glob("*.json") if json.loads(p.read_text())["name"] == name)
    original = record.read_text()
    data = json.loads(original)
    journals = Path("/var/lib/incus-backup/journals")
    before = set(journals.iterdir())
    try:
        data["repo"] = "0" * 64
        record.write_text(json.dumps(data))
        result = subprocess.run([runner, "run", name, "--yes"], capture_output=True, text=True)
        assert result.returncode != 0 and "repository ID differs" in result.stderr
        assert set(journals.iterdir()) == before
    finally:
        record.write_text(original)
    print("PASS wrong repository ID rejected before capture", flush=True)


def main():
    assert Path("/etc/incus-backup-synthetic-host-lab").is_file()
    assert run("hostname", "-s").strip() == "backup-guests-lab"
    if len(sys.argv) == 5 and sys.argv[2] == "fixture":
        name, fingerprint = sys.argv[3:]
        assert name in ("hostlab-restore-container", "hostlab-restore-virtual-machine")
        images = json.loads(run("incus", "image", "list", "--project", "prod", "--format", "json"))
        image = next(i for i in images if i["fingerprint"] == fingerprint)
        if image["type"] == "virtual-machine":
            checkout = Path(json.loads(Path("/etc/deploy-guest.json").read_text())["checkout"])
            spec = checkout / "guests/synthetic/deployment.nix"
            vm = checkout / "guests/synthetic-vm/deployment.nix"
            vm.parent.mkdir(exist_ok=True)
            vm.write_text(spec.read_text().replace('"container"', '"virtual-machine"'))
            run("chown", "-R", "nobody", vm.parent)
            git = ["runuser", "-u", "nobody", "--", "git", "-C", checkout]
            run(*git, "add", ".")
            run(*git, "-c", "user.name=Lab", "-c", "user.email=lab@example.invalid",
                "commit", "--allow-empty", "-qm", "vm")
            image["properties"].update({"user.service.kind": "synthetic-vm",
                                        "user.service.revision": run(*git, "rev-parse", "HEAD").strip(),
                                        "user.service.repository": "lab/synthetic"})
            run("incus", "image", "edit", fingerprint, "--project", "prod", input=json.dumps(image))
        props = image["properties"]
        run("incus", "config", "set", name, "--project", "prod",
            "user.service.kind=" + props["user.service.kind"],
            "user.service.revision=" + props["user.service.revision"])
        enroll(name)
        run(runner, "run", name, "--yes")
        return
    if not config.exists():
        prepare()
    for name in services:
        if "Already enrolled" not in run(runner, "enroll", name, stdin=subprocess.DEVNULL):
            enroll(name)
        print("Enrolled", name, flush=True)
    records = [json.loads(p.read_text()) for p in Path("/var/lib/incus-backup/instances").glob("*.json")]
    assert len(set(r["repo"] for r in records)) == len(services)
    reject_misrouting("hostlab-app")

    def history():
        return json.loads(run(runner, "history", "--json"))

    before = history()
    run(runner, "dispatch", "morning")
    assert history() == before
    if not before:
        run(runner, "dispatch", "night")
    first = history()
    assert len(first) == len(services)
    assert {p["manifest"]["binding"]["repository_id"] for p in first} == {r["repo"] for r in records}
    assert all(len(p["manifest"]["recovery_point"]) <= 64 for p in first)
    assert "hostlab-app" in run(runner, "status")
    # Place the second fixture window just after the latest successful capture.
    last = max(p["manifest"]["recovery_metadata"]["capture_timestamp_unix"] for p in first)
    due = (last // 60 + 1) * 60
    time.sleep(max(0, due + 1 - time.time()))
    settings = json.loads(config.read_text())
    settings["windows"]["afternoon"] = time.strftime("%H:%M", time.localtime(due))
    config.write_text(json.dumps(settings))
    run("incus", "exec", "hostlab-app", "--project", "prod", "--", "sh", "-c",
        "head -c 1048576 /dev/urandom > /persist/new-data")
    run(runner, "dispatch", "afternoon")
    second = history()
    assert len(second) == 2 * len(services)
    run(runner, "dispatch", "afternoon")
    assert history() == second
    print(run(runner, "history", "--latest"))
    protected = next(p["manifest"]["recovery_point"] for p in first
                     if p["manifest"]["instance"] == "hostlab-app")
    run("incus", "config", "set", "hostlab-app", "--project", "prod", "user.service.backup-point=" + protected)
    run(runner, "prune", "--yes")
    assert len(history()) == len(services) + 1
    run("incus", "config", "unset", "hostlab-app", "--project", "prod", "user.service.backup-point")
    run(runner, "prune", "hostlab-app", "--yes")
    assert len(json.loads(run(runner, "history", "--verify", "--json"))) == len(services)
    output = run(runner, "run", "hostlab-app", "--yes")
    archive = next(line.split()[1] for line in output.splitlines() if line.startswith("archived "))
    repo = next(r["repo"] for r in records if r["name"] == "hostlab-app")
    receipt = Path(f"/var/lib/incus-backup/verified-{repo}.json")
    assert json.loads(receipt.read_text())["archive"] == archive
    run(runner, "prune", "hostlab-app", "--yes")
    assert json.loads(receipt.read_text())["archive"] == archive
    print("PASS independent repositories, interactive escrow, policy windows, retention and full verification")


if __name__ == "__main__":
    main()
