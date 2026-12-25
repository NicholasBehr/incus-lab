"""Root-only entry point invoked by the locked host enrollment."""

import fcntl
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

if os.getuid() != 0:
    sys.exit("root required")
subprocess.run(["guest-state", "status"], check=True, stdout=subprocess.DEVNULL)
os.umask(0o077)
lock = open("/run/observer-enroll.lock", "a")
fcntl.flock(lock, fcntl.LOCK_EX)
base = Path("/persist/observer-client")
if not base.exists() and sys.argv[1:] in (["status"], ["due"]):
    print("none" if sys.argv[1] == "status" else "no")
    sys.exit(0)
base.mkdir(exist_ok=True)
if base.is_symlink() or base.stat().st_uid or base.stat().st_mode & 0o077:
    sys.exit("unsafe observer credential directory")
active = base / "current"
old = str(active.readlink()) if active.is_symlink() else "none"
if old not in ("none", "a", "b"):
    sys.exit("invalid previous slot")
if sys.argv[1:] == ["status"]:
    print(old)
elif sys.argv[1:] in (["enable"], ["renew"]):
    if sys.argv[1] == "renew" and (
        old == "none"
        or time.time() - (active / "password").stat().st_mtime < 90 * 86400
    ):
        sys.exit(0)
    status = json.loads(
        subprocess.check_output(["tailscale", "status", "--json"], timeout=10)
    )
    me = status["Self"]
    if (
        status["BackendState"] != "Running"
        or not me["Online"]
        or "tag:kafka-reader" not in (me.get("Tags") or [])
    ):
        sys.exit("Require an online node with tag:kafka-reader")
    brokers = [
        p for p in status["Peer"].values() if "tag:kafka" in (p.get("Tags") or [])
    ]
    if len(brokers) != 1 or not brokers[0]["Online"]:
        sys.exit("Require exactly one visible Kafka broker, online")
    broker = brokers[0]
    host = broker["DNSName"].removesuffix(".")
    if not re.fullmatch(r"kafka(-[0-9]+)?[.][a-z0-9-]+[.]ts[.]net", host):
        sys.exit("Unexpected broker DNS name")
    address = next(ip for ip in broker["TailscaleIPs"] if ":" not in ip)
    conn = socket.create_connection((address, 9094), timeout=60)
    conn.sendall(b"-" if old == "none" else old.encode())
    reply = conn.makefile("rb")
    pair = reply.readline(512).rstrip(b"\n").split(b" ")
    slot = "b" if old == "a" else "a"
    if (
        len(pair) not in (2, 3)
        or not re.fullmatch(b"observe-[a-f0-9]{32}-" + slot.encode(), pair[0])
        or not re.fullmatch(b"[a-f0-9]{64}", pair[1])
    ):
        sys.exit("Invalid or denied Kafka enrollment")
    user, secret = pair[:2]
    stage = base / slot
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir()
    for name, data in (
        ("username", user),
        ("password", secret),
        ("hostname", host.encode()),
    ):
        with (stage / name).open("xb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
    if len(pair) == 3:
        policy = json.loads(pair[2])
        if not policy or not all(mode == "r" for mode in policy.values()):
            sys.exit("Invalid reader scope")
        (stage / "access").write_bytes(pair[2])
    # PID 1 loads candidate credentials into an isolated unprivileged process.
    if subprocess.call(["systemctl", "restart", f"observe-probe@{slot}.service"]):
        shutil.rmtree(stage)
        conn.sendall(b"-")
        sys.exit("Kafka access probe failed")
    link = base / "next"
    link.unlink(missing_ok=True)
    link.symlink_to(slot)
    link.replace(active)
    subprocess.run(["sync", "-f", base], check=True)
    conn.sendall(b"+")
    acknowledged = reply.read(1)
    subprocess.run(
        ["systemctl", "restart", "observe-feed.service", "observe-dispatch.service"],
        check=True,
    )
    if old != "none":
        shutil.rmtree(base / old)
    if acknowledged != b"+":
        sys.exit("Check interrupted observer rotation")
    print("installed")
else:
    sys.exit("expected status, enable or renew")
