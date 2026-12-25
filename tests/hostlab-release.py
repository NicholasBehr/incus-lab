"""After hostlab-kafka.py on the disposable nested host. No public endpoints."""

import os
from pathlib import Path
import socket
import subprocess
import time

assert Path("/etc/incus-backup-synthetic-host-lab").is_file()
assert socket.gethostname() == "backup-guests-lab"
assert socket.gethostbyname("kafka.example.ts.net") == "10.78.0.2"
assert Path("/var/lib/kafka-test.pem").is_file()


def broker(*args):
    subprocess.run(
        [
            "incus",
            "--project",
            "prod",
            "exec",
            "kafka",
            "--",
            "/run/current-system/sw/bin/" + args[0],
            *args[1:],
        ],
        check=True,
    )


def lease():
    sock = socket.create_connection(("10.78.0.2", 9094), timeout=30)
    sock.sendall(b"G")
    return sock, sock.makefile("rb").readline(128).strip().decode()


# Reset the synthetic whois role after an interrupted run.
broker("rm", "-f", "/run/github-runner")

# A host writer cannot request the GitHub role.
try:
    denied, reply = lease()
    assert not reply
    denied.close()
except ConnectionResetError:
    pass
broker("touch", "/run/github-runner")
env = dict(os.environ, INCUS_RELEASE_TEST_CA="/var/lib/kafka-test.pem")
unit = "incus-release-listener.service"
log = Path("/run/release-sync-count")
fail = Path("/run/release-sync-fail")
checkpoint = Path("/var/lib/incus-event-keys/release-offset")


def count():
    return len(log.read_text().splitlines()) if log.exists() else 0


def offset():
    return int(checkpoint.read_text()) if checkpoint.exists() else -1


def wait(predicate):
    for _ in range(120):
        if predicate():
            return
        time.sleep(0.5)
    raise AssertionError(f"listener timeout, count={count()} offset={offset()}")


def send(repo="NicholasBehr/incus-lab"):
    subprocess.run(
        ["events", "release-publish", repo, "a" * 64, "42"],
        env=env,
        check=True,
        timeout=45,
    )


def ctl(action):
    subprocess.run(["systemctl", action, unit], check=True, timeout=40)


# Exercise the real broker ACLs. No credentials in argv or output.
probe = """
from confluent_kafka import KafkaError, Producer
import sys
username, password = sys.stdin.read().strip().split(":")
p = Producer({"bootstrap.servers":"kafka.example.ts.net:9092","security.protocol":"SASL_SSL","ssl.ca.location":"/var/lib/kafka-test.pem",
              "sasl.mechanism":"SCRAM-SHA-512","sasl.username":username,
              "sasl.password":password,"message.timeout.ms":10000})
result = []
p.produce(sys.argv[1], b"{}",key=b"fixture",on_delivery=lambda e,m:result.append(e.code() if e else 0))
assert p.flush(15) == 0 and result == [KafkaError.TOPIC_AUTHORIZATION_FAILED],result
"""
conn, reply = lease()
user, password = reply.split(" ")
assert user == "github-release-a"
host = Path("/persist/etc/incus-events")
for topic, login in [
    ("incus.health.v1", user + ":" + password),
    (
        "github.releases.v1",
        (host / "username").read_text().strip()
        + ":"
        + (host / "password").read_text().strip(),
    ),
]:
    subprocess.run(
        ["python3", "-c", probe, topic], input=login, text=True, check=True, timeout=30
    )
print("PASS publisher identities cannot write each other's topics")
conn.sendall(b"+")
assert conn.recv(1) == b"+"
conn.close()


def retired(secret):
    check = subprocess.run(
        [
            "incus",
            "--project",
            "prod",
            "exec",
            "kafka",
            "--",
            "/run/current-system/sw/bin/kafka-enroll",
            "probe",
            "github-release-a",
        ],
        input=secret.encode(),
        capture_output=True,
        timeout=30,
    )
    assert check.returncode != 0


retired(password)
conn, interrupted = lease()
assert interrupted.startswith("github-release-a ")
broker("systemctl", "restart", "kafka-enrollment")
conn.close()


# Startup must retire a stranded grant even if no new runner arrives.
def grant_retired():
    result = subprocess.run(
        [
            "incus",
            "--project",
            "prod",
            "exec",
            "kafka",
            "--",
            "/run/current-system/sw/bin/kafka-enroll",
            "check",
            "github-release-a",
        ],
        capture_output=True,
        timeout=30,
    )
    return result.returncode == 1 and result.stderr.strip().endswith(
        b'Error: "Publisher credential mismatch"'
    )


wait(grant_retired)
retired(interrupted.split(" ")[1])
print("PASS broker restart retired an unacknowledged release grant")
conn, another = lease()
assert another != reply
conn.close()
# A new grant is serialized behind disconnect cleanup.
conn, current = lease()
assert current != another
conn.sendall(b"+")
assert conn.recv(1) == b"+"
conn.close()
retired(another.split(" ")[1])
retired(current.split(" ")[1])
print("PASS short-lived release credentials, cross-role denial and disconnect cleanup")
old = offset()
initial = count()
send("outside/repository")
wait(lambda: offset() > old)
assert count() == initial
old = offset()
ctl("stop")
for _ in range(5):
    send()
assert offset() == old
fail.touch()
try:
    ctl("start")
    wait(lambda: count() > initial)
    assert offset() == old
finally:
    fail.unlink(missing_ok=True)
wait(lambda: offset() == old + 5)
assert count() == initial + 2
ctl("restart")
time.sleep(8)
assert count() == initial + 2
send()
wait(lambda: offset() == old + 6)
assert count() == initial + 3
print(
    "PASS foreign hint ignored, burst coalesced, failed sync replayed, restart resumed"
)

broker("rm", "/run/github-runner")
