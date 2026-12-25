"""Run on the disposable nested backup-lab host with the isolated broker only."""

import json
import socket
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

if not __debug__ or not Path("/etc/incus-backup-synthetic-host-lab").is_file():
    raise SystemExit("This test requires a disposable backup-lab host")
host = socket.gethostname()
assert host == "backup-guests-lab"
cfg = json.loads(Path("/etc/incus-events.json").read_text())
if cfg["broker"] is None:
    # Only the synthetic inner prod from hostlab-kafka.py.
    instance, project = "kafka", "prod"
    directory = Path("/persist/etc/incus-events")
    assert cfg["testCAFile"] == "/var/lib/kafka-test.pem"
    assert (directory / "hostname").read_text().strip() == "kafka.example.ts.net"
    assert socket.gethostbyname("kafka.example.ts.net") == "10.78.0.2"
    files = ("hostname", "username", "password")
else:
    assert cfg["broker"] in {"10.78.0.42:9092", "10.78.0.43:9092"}
    instance, project = "kafka-test", "test"
    directory = Path("/root/certs")
    files = ("username", "password")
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


def run(*args, **kwargs):
    return subprocess.run(args, text=True, check=True, timeout=100, **kwargs)


def broker(cmd):
    run(
        "incus", "--force-local", "exec", instance, "--project", project, "--",
        "/run/current-system/sw/bin/bash", "-lec", cmd,
    )


def burst(topic, first_ms, rejection=None):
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
    for file in files:
        unit.append(f"--property=LoadCredential={file}:{directory / file}")
    sample = json.loads(
        run("events", "sample", topic, capture_output=True).stdout.splitlines()[0]
    )
    if rejection == "payload":
        sample["data"] = {"invalid": True}
    # Keep the actual topic schema. The timestamps encode partition order.
    records = []
    for i in range(1 if rejection else batch):
        sample["observed_at_ms"] = first_ms + i
        records.append(json.dumps(sample))
    result = subprocess.run(
        [*unit, "/run/current-system/sw/bin/events", "_send", topic],
        check=False,
        input="\n".join(records) + "\n",
        text=True,
        capture_output=True,
        timeout=35,
    )
    if rejection:
        assert result.returncode and rejection in result.stderr, result.stderr[-500:]
    else:
        assert result.returncode == 0, (topic, result.stderr[-500:])
        assert f"{batch}/{batch} acknowledged" in result.stdout, result.stdout


def sweep():
    started = time.monotonic()
    first_ms = time.time_ns() // 1_000_000 - batch
    with ThreadPoolExecutor(max_workers=7) as pool:
        list(pool.map(lambda topic: burst(topic, first_ms), topics))
    print(
        f"PASS {len(topics) * batch} writes acknowledged in {time.monotonic() - started:.2f}s",
        flush=True,
    )
    return first_ms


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


def tombstones():
    # Seed a previously known guest, then exercise the ordinary complete scan.
    run("events", "publish")
    tracked = {}
    for topic in topics:
        file = Path(f"/var/lib/incus-event-keys/{host}-incus.{topic}.v1.json")
        if topic in {"backup", "deployment", "health"}:
            original = json.loads(file.read_text())
            assert original and "retired-fixture" not in original
            tracked[file] = original
            file.write_text(json.dumps([*original, "retired-fixture"]))
        else:
            assert not file.exists()
    run("events", "publish")
    for file, original in tracked.items():
        assert json.loads(file.read_text()) == original
    broker("python3 /root/stress-read.py tombstones")


run(
    "incus", "--force-local", "file", "push", "--project", project,
    str(Path(__file__).with_name("stress-read.py")), f"{instance}/root/stress-read.py",
)
run("systemctl", "stop", *(u + ".timer" for u in units))
try:
    run("systemctl", "stop", *(u + ".service" for u in units))
    run("events", "doctor")
    burst("health", 1, "expired observation")
    burst("health", time.time_ns() // 1_000_000, "payload")
    tombstones()
    first_ms = sweep()
    broker("systemctl kill --signal=SIGKILL kafka.service")
    outage()
    broker(
        "for _ in {1..60}; do if systemctl is-active --quiet kafka-topics && guest-health --json; then break; fi; sleep 1; done; "
        "systemctl is-active --quiet kafka-topics; guest-health --json; python3 /root/stress-read.py "
        + str(first_ms)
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
    run("systemctl", "stop", *(u + ".timer" for u in units))
    run("systemctl", "stop", *(u + ".service" for u in units))
    first_ms = sweep()
    broker(f"python3 /root/stress-read.py {first_ms} {batch}")
    print("PASS stale and malformed input rejection, crash and two stalls with recovery")
finally:
    broker(
        "systemctl kill --signal=SIGCONT kafka.service || true; systemctl start kafka kafka-topics"
    )
    run("systemctl", "start", *(u + ".timer" for u in units))
