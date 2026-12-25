"""Disposable nested VM only, after hostlab-kafka.py and the T3 image transfer."""

import json
import os
import runpy
import subprocess
import time
from pathlib import Path

from confluent_kafka import KafkaError, Producer

lab = runpy.run_path(str(Path(__file__).with_name("hostlab-kafka.py")))
incus, client, sudo, yes = (lab[k] for k in ("incus", "client", "sudo", "yes"))
assert Path("/etc/incus-backup-synthetic-host-lab").exists()
assert Path("/var/lib/kafka-test.pem").is_file()
name = "t3-lab"


def guest(cmd, data=None):
    return incus(
        "exec",
        name,
        "--",
        "/run/current-system/sw/bin/bash",
        "-ec",
        "export PATH=/run/current-system/sw/bin; " + cmd,
        data=data,
    )


def wait(cmd):
    for _ in range(90):
        try:
            if guest("if " + cmd + "; then echo ready; fi").endswith("ready"):
                return
        except subprocess.CalledProcessError as e:
            if e.returncode != 127:
                raise
        time.sleep(1)
    raise AssertionError(cmd)


def setup():
    checkout = lab["root"] / "checkout"
    service = checkout / "guests/t3code"
    service.mkdir()
    definition = (checkout / "guests/kafka/deployment.nix").read_text()
    (service / "deployment.nix").write_text(
        definition.replace("kafka-deployment-health", "guest-health")
        .replace("4GiB", "12GiB")
        .replace("nesting = false", "nesting = true")
    )
    (service / "VERSION").write_text("2.4.0\n")
    run = lab["run"]
    run("chown", "-R", "nobody", service)
    git = ["runuser", "-u", "nobody", "--", "git", "-C", checkout]
    run(*git, "add", "guests/t3code")
    run(
        *git,
        "-c",
        "user.name=Lab",
        "-c",
        "user.email=lab@example.invalid",
        "commit",
        "-qm",
        "Synthetic T3 guest",
    )
    revision = run(*git, "rev-parse", "HEAD")
    incus(
        "image",
        "import",
        "t3-meta.tar.xz",
        "t3-root.tar.xz",
        "--alias",
        "synthetic-t3",
        "user.service.version=2.4.0",
        "user.service.artifact-1=verified",
        "user.service.kind=t3code",
        "user.service.repository=lab/fixture",
        "user.service.revision=" + revision,
        "user.service.attested=" + revision,
    )
    incus(
        "init",
        "synthetic-t3",
        name,
        "-c",
        "security.nesting=true",
        "-c",
        "security.privileged=false",
        "-c",
        "security.guestapi=true",
        "-c",
        "limits.cpu=1",
        "-c",
        "user.service.revision=" + revision,
        "-c",
        "limits.memory=2GiB",
        "-c",
        "user.service.kind=t3code",
        "-c",
        "user.service.project=prod",
        "-d",
        "root,size=12GiB",
    )
    incus("storage", "volume", "create", "fast", "t3-lab-persist", "size=1GiB")
    incus(
        "config",
        "device",
        "add",
        name,
        "persist",
        "disk",
        "pool=fast",
        "source=t3-lab-persist",
        "path=/persist",
    )
    incus("start", name)
    wait("guest-state identity >/dev/null")
    guest("guest-state prepare --initialize")
    incus("restart", name, "--timeout", "120")
    wait("systemctl is-active --quiet t3code")
    wait("ip -4 -o addr show dev eth0 | grep -q inet")
    guest(
        """
        cp -L /etc/hosts /etc/hosts.fixture
        echo '10.78.0.2 kafka.example.ts.net' >> /etc/hosts.fixture
        mv -T /etc/hosts.fixture /etc/hosts
        cat >/etc/ssl/certs/test.pem
        mv -T /etc/ssl/certs/test.pem /etc/ssl/certs/ca-certificates.crt
    """,
        Path("/var/lib/kafka-test.pem").read_text(),
    )
    assert guest("observe-enroll status") == "none"


def rotate():
    if guest("observe-enroll status") == "none":
        assert "kafka" in guest("enroll-service list").splitlines()
        t = client("setup", name, "kafka")
        sudo(t)
        yes(t, b"Enroll kafka on t3-lab")
        # The fixture intentionally has no GitHub or Codex login.
        t.read(b"installed", 180)
        t.read(b"exit status: 3", 30)
        assert t.proc.wait(timeout=30) != 0
        os.close(t.fd)
    else:
        t = lab["lab"]["c"]["Terminal"](
            "incus",
            "--project",
            "prod",
            "exec",
            name,
            "--",
            "/run/current-system/sw/bin/enroll-service",
            "enroll",
            "kafka",
        )
        t.finish(180)
    assert "observer enrolled" in guest("enroll-service status kafka")
    wait("systemctl is-active --quiet observe-feed")


def produce(username, password, topic, key, content, expected):
    p = Producer(
        {
            "bootstrap.servers": "kafka.example.ts.net:9092",
            "security.protocol": "SASL_SSL",
            "ssl.ca.location": "/var/lib/kafka-test.pem",
            "sasl.mechanism": "SCRAM-SHA-512",
            "sasl.username": username,
            "sasl.password": password,
            "message.timeout.ms": 10000,
        }
    )
    result = []
    p.produce(
        topic,
        json.dumps(content).encode(),
        key=key,
        on_delivery=lambda e, m: result.append(e.code() if e else 0),
    )
    assert p.flush(15) == 0 and result == [expected], result


def test():
    assert guest("observe-enroll status") == "a"
    guest("runuser -u t3code -- test ! -r /persist/observer-client/current/password")
    assert guest(
        "runuser -u t3code -- observe watch health --until healthy"
    ).startswith("Watch")
    host, secret = lab["credentials"]()

    def send():
        produce(
            host,
            secret.decode(),
            "incus.health.v1",
            "incus-lab/host",
            {
                "schema": 1,
                "source": "incus-lab",
                "subject": "host",
                "observed_at_ms": int(time.time() * 1000),
                "valid_for_seconds": 120,
                "data": {
                    "status": "healthy",
                    "system": "running",
                    "incus_available": True,
                },
            },
            0,
        )

    send()
    wait("""runuser -u t3code -- observe health --json | grep -q '"fresh": true'""")
    wait("runuser -u t3code -- observe watches | grep -q matched")
    assert "queued" in guest("runuser -u t3code -- observe watches")
    # A CLI double receives only the fixed diagnostic, never a live agent turn.
    guest("""
       mkdir -p /run/fixture /run/systemd/system/observe-dispatch.service.d
       cat >/run/fixture/t3code <<'SH'
#!/run/current-system/sw/bin/bash
set -eu
test "$1 $2" = "thread start"
cat >/var/lib/t3code/.t3/userdata/synthetic-diagnostic
echo synthetic-thread
SH
       chmod +x /run/fixture/t3code
       echo -e '[Service]\\nEnvironment=PATH=/run/fixture:/run/current-system/sw/bin' >/run/systemd/system/observe-dispatch.service.d/test.conf
       systemctl daemon-reload
       systemctl restart observe-dispatch
       runuser -u t3code -- mkdir -p /var/lib/t3code/projects/incus-lab/.git
    """)
    wait("runuser -u t3code -- observe watches | grep -q synthetic-thread")
    assert "Read-only Incus diagnostic" in guest(
        "cat /var/lib/t3code/.t3/userdata/synthetic-diagnostic"
    )
    user = guest("cat /persist/observer-client/current/username")
    assert user.startswith("observe-") and user.endswith("-a")
    reader = guest("cat /persist/observer-client/current/password")
    for topic in ("incus.health.v1", "github.releases.v1"):
        produce(
            user,
            reader,
            topic,
            "fixture",
            {},
            KafkaError.TOPIC_AUTHORIZATION_FAILED,
        )
    selected = {"incus.health.v1": "r"}
    lab["edit_policy"](user[:-2], selected)
    rotate()
    assert json.loads(guest("cat /persist/observer-client/current/access")) == selected
    assert guest("observe-enroll status") == "b"
    guest("touch -d @1 /persist/observer-client/current/password")
    guest("systemctl start observe-renew")
    assert guest("observe-enroll status") == "a"
    assert reader != guest("cat /persist/observer-client/current/password")
    send()
    wait("runuser -u t3code -- observe history host | grep -q healthy")
    # Neither an ambiguous broker nor an unauthorized caller may rotate.
    guest(
        "touch /run/extra-broker; if observe-enroll enable; then exit 1; fi; rm /run/extra-broker"
    )
    lab["guest"]("touch", "/run/deny-reader")
    guest("if observe-enroll enable; then exit 1; fi")
    assert guest("observe-enroll status") == "a"
    lab["guest"]("kafka-enroll", "revoke", user)
    guest("touch -d @1 /persist/observer-client/current/password")
    guest("if systemctl start observe-renew; then exit 1; fi")
    assert guest("observe-enroll status") == "a"
    print(
        "PASS enrollment, TLS observation, queued watch, CLI double, denied writes, manual/automatic renewal and denied re-enrollment"
    )


if __name__ == "__main__":
    setup()
    rotate()
    test()
