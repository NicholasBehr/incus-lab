"""Time real rotation captures in the disposable signed loopback fixture."""
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import time

fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
run, incus = fixture["run"], fixture["incus"]
config = Path("/etc/backup-guests-instances.json")
kind, = sys.argv[1:]
if (not __debug__ or os.geteuid() or kind not in ("container", "virtual-machine")
        or not Path("/etc/incus-backup-synthetic-host-lab").is_file()
        or run("hostname", "-s") != "backup-guests-lab"):
    raise SystemExit("disposable root fixture required")
original = config.read_bytes()
settings = json.loads(original)
assert settings["enrollment"]["trust"]["storage"] == "box@127.0.0.1"
assert not settings.get("incremental_rotation")
name = "hostlab-restore-" + kind
os.umask(0o077)


def status():
    return json.loads(run("backup-guests", "status", name, "--json"))["services"][0]


def wait_ready():
    # Rapid consecutive synthetic captures can send ACPI shutdown before
    # userspace is listening. A resumed VM is not yet application-ready.
    if kind == "virtual-machine":
        for _ in range(120):
            probe = subprocess.run(["incus", "--project", "prod", "exec", name,
                                    "--", "systemctl", "is-active", "systemd-logind"],
                                   capture_output=True)
            if probe.returncode == 0:
                return
            time.sleep(1)
        raise RuntimeError("VM did not become ready for graceful shutdown")


def capture(label, reuse=False):
    wait_ready()
    before = status()
    start = time.monotonic()
    result = subprocess.run(["backup-guests", "rotation-capture", name],
                            text=True, capture_output=True)
    elapsed = time.monotonic() - start
    assert not result.returncode, result.stderr[-1200:]
    after = status()
    assert after["last_capture"] > before["last_capture"]
    lock = re.search(r"lock held for ([\d.]+)s", result.stderr)
    assert lock, result.stderr
    print(kind, label, "wall", round(elapsed, 3), "lock", lock[1], flush=True)
    report = re.search(r"Volume verification read ([\d,]+) bytes, reused ([\d,]+)", result.stderr)
    assert bool(report) == reuse, result.stderr
    if report:
        read, reused = (int(n.replace(",", "")) for n in report.groups())
        print("read", read, "reused", reused, flush=True)
        assert after["full_read"] == before["full_read"]
        assert reused >= 1024 * 2**20
        assert read == (8 * 2**20 if label == "changed" else 0)
    else:
        assert after["full_read"] > before["full_read"]
    wait_ready()
    return result.stderr


wait_ready()
assert status()["signed"]
assert status()["rotation_verification"] == "full"
if os.environ.get("HOSTLAB_REUSE_SEED") == "1":
    assert incus("exec", name, "--", "stat", "-c", "%s", "/persist-data/large") == str(2**30)
    incus("exec", name, "--", "test", "!", "-e", "/persist-data/new")
else:
    incus("exec", name, "--", "sh", "-ec",
          "test ! -e /persist-data/large && dd if=/dev/urandom of=/persist-data/large bs=1M count=1024 conv=fsync")
digest = incus("exec", name, "--", "sha256sum", "/persist-data/large")
if os.environ.get("HOSTLAB_REUSE_SEED") != "1":
    capture("seed")
capture("unchanged full")
settings["incremental_rotation"] = True
try:
    config.write_text(json.dumps(settings))
    assert status()["rotation_verification"] == "incremental candidate"
    capture("unchanged incremental", True)
    incus("exec", name, "--", "dd", "if=/dev/urandom", "of=/persist-data/new",
          "bs=1M", "count=8", "conv=fsync")
    capture("changed", True)
    binding = json.loads((fixture["registry"] / (status()["service_id"] + ".json")).read_bytes())
    receipt = Path("/var/lib/incus-backup") / ("verified-" + binding["repo"] + ".json")
    evidence = json.loads(receipt.read_bytes())
    evidence["full_read"] = int(time.time()) - 41 * 86400
    receipt.write_text(json.dumps(evidence))
    # Expired evidence makes health fail until full readback succeeds.
    assert "No recent verified baseline" in capture("expired")
    before = status()
    fixture["rotate"](kind)
    after = status()
    assert after["image"] != before["image"] and after["full_read"] == before["full_read"]
    assert after["last_capture"] > before["last_capture"]
    assert incus("exec", name, "--", "sha256sum", "/persist-data/large") == digest
    check = run("backup-guests", "verify", name)
    assert [s for s in check.splitlines() if s.startswith("Checking ")] == ["Checking " + name]
    print(kind, "rotated, original volume intact, scoped full check passed", flush=True)
finally:
    config.write_bytes(original)
