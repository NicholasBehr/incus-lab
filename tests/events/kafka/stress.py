"""Run on the disposable nested backup-lab host with the isolated broker only."""

import json
import socket
import subprocess
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

assert Path("/etc/incus-backup-synthetic-host-lab").is_file()
host = socket.gethostname()
assert host == "backup-guests-lab"
cfg = json.loads(Path("/etc/incus-events.json").read_text())
assert cfg["broker"] in {"10.78.0.42:9092", "10.78.0.43:9092"}
topics = [
    "health",
    "resources",
    "storage",
    "backup",
    "deployment",
    "operations",
    "inventory",
]
units = [f"incus-events-{t}" for t in topics]
batch = 2000
tag = uuid.uuid4().hex


def run(*args, **kwargs):
    return subprocess.run(args, text=True, check=True, timeout=100, **kwargs)


def broker(cmd):
    run("incus", "exec", "kafka-test", "--project", "test", "--", "bash", "-lec", cmd)


def burst(topic, stale=False):
    # Exercise the packaged sender, with the same account and credentials as the timers.
    unit = [
        "systemd-run",
        "--quiet",
        "--pipe",
        "--wait",
        "--collect",
        "--uid=incus-events",
        "--property=RuntimeMaxSec=25s",
    ]
    for file in ("ca.pem", "client.pem", "client.key"):
        unit.append(f"--property=LoadCredential={file}:/root/certs/{file}")
    sample = json.loads(
        run("events", "sample", topic, capture_output=True).stdout.splitlines()[0]
    )
    sample["data"]["stress"] = tag
    sample["data"]["padding"] = "x" * 512
    if stale:
        sample["observed_at_ms"] -= 600000
    records = []
    for i in range(1 if stale else batch):
        sample["data"]["sequence"] = i
        sample["subject"] = f"guest/stress-{i}"
        records.append(json.dumps(sample))
    result = subprocess.run(
        [*unit, "/run/current-system/sw/bin/events", "_send", topic],
        check=False,
        input="\n".join(records) + "\n",
        text=True,
        capture_output=True,
        timeout=35,
    )
    if stale:
        assert result.returncode and "expired observation" in result.stderr
    else:
        assert result.returncode == 0, (topic, result.stderr[-500:])
        assert f"{batch}/{batch} acknowledged" in result.stdout, result.stdout


def sweep():
    started = time.monotonic()
    with ThreadPoolExecutor(max_workers=7) as pool:
        list(pool.map(burst, topics))
    print(
        f"PASS {len(topics) * batch} writes acknowledged in {time.monotonic() - started:.2f}s",
        flush=True,
    )


def outage():
    failed = subprocess.run(
        ["events", "publish"], check=False, capture_output=True, timeout=40
    )
    assert failed.returncode != 0
    assert all(f"incus.{topic}.v1".encode() in failed.stdout for topic in topics)
    status = json.loads(run("events", "status", "--json", capture_output=True).stdout)
    assert len(status) == 7 and all(row["result"] == "exit-code" for row in status), (
        status
    )
    assert all(
        row["timer"] == "inactive" and row["age_seconds"] is not None for row in status
    )
    assert not Path("/var/lib/incus-events").exists()


run("systemctl", "stop", *(u + ".timer" for u in units))
try:
    run("systemctl", "stop", *(u + ".service" for u in units))
    run("events", "doctor")
    burst("health", stale=True)
    sweep()
    broker("systemctl kill --signal=SIGKILL kafka.service")
    outage()
    broker(
        "for _ in {1..60}; do if systemctl is-active --quiet kafka-topics && guest-health --json; then break; fi; sleep 1; done; "
        "systemctl is-active --quiet kafka-topics; guest-health --json; python3 /root/stress-read.py "
        + tag
        + " "
        + str(batch)
    )
    run("events", "publish")
    for _ in range(2):
        # A suspended JVM keeps the socket open without processing requests.
        broker("systemctl kill --signal=SIGSTOP kafka.service")
        outage()
        broker("systemctl kill --signal=SIGCONT kafka.service")
        run("events", "doctor")
        run("events", "publish")
    # systemd may unload successful oneshots while their timers are stopped.
    # Reattach the timers before checking the normal scheduled status view.
    run("systemctl", "start", *(u + ".timer" for u in units))
    run("events", "publish")
    recovered = json.loads(
        run("events", "status", "--json", capture_output=True).stdout
    )
    assert len(recovered) == 7 and all(
        row["timer"] == "active"
        and row["result"] == "success"
        and 0 <= row["age_seconds"] < row["ttl_seconds"]
        for row in recovered
    )
    tag = uuid.uuid4().hex
    sweep()
    broker("python3 /root/stress-read.py " + tag + " " + str(batch))
    print("PASS stale input rejection, crash and two stalls with recovery")
finally:
    broker(
        "systemctl kill --signal=SIGCONT kafka.service || true; systemctl start kafka kafka-topics"
    )
    run("systemctl", "start", *(u + ".timer" for u in units))
