"""Run after both signed enrollments in the isolated loopback cutover lab."""
import json
from pathlib import Path
import re
import runpy
import subprocess
import sys
import time

fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-cutover.py")))
root, run, incus = (fixture[k] for k in ("root", "run", "incus"))


def retained(name):
    status = json.loads(run("backup-guests", "status", name, "--json"))
    return status["services"][0]["local_snapshot"]


def snapshots(service):
    return {s for s in run("zfs", "list", "-H", "-o", "name", "-t", "snapshot").splitlines()
            if "/custom/prod_" + service + "-persist" in s and "@snapshot-backup-guests-" in s}


def hold(service):
    fixture["ready"](service)
    before = snapshots(service)
    assert len(before) == 2
    snap = sorted(before)[-1]
    run("zfs", "hold", "rolling-test", snap)
    try:
        run("backup-guests", "run", service, "--yes")
        assert before < snapshots(service) and len(snapshots(service)) == 4
    finally:
        run("zfs", "release", "rolling-test", snap)
    fixture["ready"](service)
    run("backup-guests", "run", service, "--yes")
    assert len(snapshots(service)) == 2 and not before.intersection(snapshots(service))
    print("PASS deferred whole-set eviction on ZFS hold", service, flush=True)


def publication(service):
    fixture["ready"](service)
    before = snapshots(service)
    directory = Path("/var/lib/incus-backup/rolling") / service
    # Fault after verification, before publishing the journal. Restrict only
    # this service's synthetic sidecar directory, leaving the old set readable.
    run("mount", "--bind", directory, directory)
    try:
        run("mount", "-o", "remount,bind,ro", directory)
        result = subprocess.run(["backup-guests", "run", service, "--yes"], text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        print(result.stdout, flush=True)
        assert result.returncode and "Read-only file system" in result.stdout
    finally:
        run("umount", directory)
    pending = snapshots(service)
    assert before < pending and len(pending) == 4
    point, = {s.split("@snapshot-")[1] for s in pending - before}
    retry = subprocess.run(["backup-guests", "run", service, "--yes"], text=True,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    print(retry.stdout, flush=True)
    retry.check_returncode()
    assert "Archived" in retry.stdout and "verifying committed" in retry.stdout
    assert "capturing and resuming" not in retry.stdout and "uploading persistence" not in retry.stdout
    assert retained(service) == point and snapshots(service) == pending - before
    print("PASS replay after commit", service, flush=True)


def retry(service):
    fixture["ready"](service)
    a = retained(service)
    before = snapshots(service)
    assert len(before) == 2 and all(s.endswith(a) for s in before)
    for role in ("persist", "persist-data"):
        incus("exec", service, "--", "sh", "-ec",
              f"echo prod:{service}:{role}:{service}-{role} >/{role}/.incus-service-volume")
    incus("exec", service, "--", "sh", "-ec",
          "echo capture >/persist/marker; echo saved >/persist-data/marker; "
          "ln -f /persist/marker /persist/hardlink; ln -sf marker /persist/link")
    incus("exec", service, "--", "dd", "if=/dev/urandom", "of=/persist-data/blob", "bs=1M", "count=48")
    digest = incus("exec", service, "--", "sha256sum", "/persist-data/blob")
    (root / (service + ".digest")).write_text(digest)
    borg = root / "borg-1.4"
    real = borg.resolve(strict=True)
    assert borg.is_symlink() and real.name == "borg"
    deny = root / "offline"
    shim = root / "outage"
    shim.write_text(f"#!/bin/sh\ntest ! -f {deny} || exit 1\nexec {real} \"$@\"\n")
    shim.chmod(0o755)
    shim.replace(borg)
    try:
        with subprocess.Popen(["backup-guests", "run", service, "--yes"], text=True,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as child:
            for line in child.stdout:
                print(line, end="", flush=True)
                if "capturing and resuming" in line and "completed" in line:
                    deny.touch()
            assert child.wait() != 0 and deny.exists()
    finally:
        deny.unlink(missing_ok=True)
        shim.symlink_to(real)
        shim.replace(borg)
    pending = snapshots(service)
    assert before < pending and len(pending) == 4 and retained(service) == a
    b, = {s.split("@snapshot-")[1] for s in pending - before}
    fixture["ready"](service)
    incus("exec", service, "--", "sh", "-ec", "echo later >/persist/marker; echo newer >/persist-data/marker")
    p = subprocess.run(["backup-guests", "run", service, "--yes"], text=True,
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    print(p.stdout, flush=True)
    p.check_returncode()
    assert "capturing and resuming" not in p.stdout
    assert retained(service) == b and snapshots(service) == pending - before
    (root / (service + ".rolling-point")).write_text(b)
    print("PASS preserved both sets, retried without recapture", service, flush=True)


def restore(service):
    point = retained(service)
    run("backup-guests", "verify", service, "--compare")
    args = ["backup-guests", "restore", "prod", service, point]
    latest = ["backup-guests", "restore", "prod", service, "--latest", "--plan"]
    assert "Using local ZFS snapshots for " + point in run(*latest)
    # Simulate loss of the local record without deleting the underlying point.
    record = Path("/var/lib/incus-backup/rolling") / service / point
    hidden = record.with_suffix(".hidden")
    record.rename(hidden)
    try:
        fallback = run(*latest)
        assert "Local clone unavailable" in fallback and "--" + point in fallback
    finally:
        hidden.rename(record)
    run(*args, "--plan")
    terminal = fixture["Terminal"](*args)
    terminal.read(b"[y/N] ")
    terminal.answer("y")
    terminal.finish()
    fixture["ready"](service)
    for path, expected in (("persist/marker", "capture"), ("persist/hardlink", "capture"),
                           ("persist/link", "capture"), ("persist-data/marker", "saved")):
        assert incus("exec", service, "--", "cat", "/" + path) == expected
    check_blob(service)
    print("PASS restored both volumes", service, flush=True)


def check_blob(service):
    digest = incus("exec", service, "--", "sha256sum", "/persist-data/blob")
    assert digest == (root / (service + ".digest")).read_text()
    links = incus("exec", service, "--", "stat", "-c", "%i", "/persist/marker", "/persist/hardlink")
    assert len(set(links.splitlines())) == 1
    assert incus("exec", service, "--", "readlink", "/persist/link") == "marker"


def remote(service):
    fixture["ready"](service)
    candidates = json.loads(run("backup-guests", "history", service, "--json"))
    b = (root / (service + ".rolling-point")).read_text()
    point, = [p for p in candidates if p["manifest"]["recovery_point"] == b]
    sid = point["manifest"]["binding"]["service_id"]
    args = ["backup-guests", "restore", "prod", service, point["archive"], "--service-id", sid]
    run(*args, "--plan")
    incus("exec", service, "--", "sh", "-ec", "echo new >/persist/marker; echo changed >/persist-data/marker")
    terminal = fixture["Terminal"](*args)
    terminal.read(b"[y/N] ")
    terminal.answer("y")
    try:
        terminal.finish()
    except RuntimeError:
        print(terminal.buffer.decode()[-4000:])
        raise
    fixture["ready"](service)
    for path, expected in (("persist/marker", "capture"), ("persist/hardlink", "capture"),
                           ("persist/link", "capture"), ("persist-data/marker", "saved")):
        assert incus("exec", service, "--", "cat", "/" + path) == expected
    check_blob(service)
    assert "service-restore-data" not in Path("/proc/self/mountinfo").read_text()
    print("PASS direct Borg restore into fresh volumes", service, flush=True)


def incremental():
    cfg = fixture["cfg"]
    original = cfg.read_bytes()
    settings = json.loads(original)
    for service in fixture["services"]:
        fixture["ready"](service)
        incus("exec", service, "--", "sh", "-ec", "echo changed >/persist-data/marker")
    due = (int(time.time()) // 60 + 1) * 60
    settings["windows"]["night"] = time.strftime("%H:%M", time.localtime(due))
    try:
        cfg.write_text(json.dumps(settings))
        time.sleep(max(0, due + 1 - time.time()))
        result = subprocess.run(["backup-guests", "dispatch", "night"], text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        print(result.stdout, flush=True)
        result.check_returncode()
    finally:
        cfg.write_bytes(original)
    for pattern in ("Snapshot comparison hashed", "Volume verification read"):
        assert len(re.findall(pattern + r" [1-9][0-9,]* bytes, reused [1-9]", result.stdout)) == 2
    run("backup-guests", "verify", "--compare")
    run("backup-guests", "verify")
    run("backup-guests", "prune", "--plan")
    print("PASS scheduled comparison, remote reuse and full verification")


if __name__ == "__main__" and sys.argv[1] == "incremental":
    incremental()
elif __name__ == "__main__":
    for name in fixture["services"]:
        {"hold": hold, "publication": publication, "retry": retry, "restore": restore, "remote": remote}[sys.argv[1]](name)
