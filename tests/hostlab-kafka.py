"""Run inside a fresh disposable backup-lab after hostlab-bootstrap and console setup.

Usage: python3 hostlab-kafka.py METADATA ROOTFS
The lab Kafka image substitutes Tailscale only. Guest and workstation identities,
the SSH and Borg repositories and the 1Password client are local test fixtures.
"""
import json
import os
from pathlib import Path
import re
import runpy
import socket
import subprocess
import sys
import tempfile

# This imports the console's root, lab hostname, synthetic marker and loopback
# storage guards before any mutation. The inner prod project exists only here.
lab = runpy.run_path(str(Path(__file__).with_name("hostlab-deploy.py")))
run, incus, admin, root, client, sudo, yes = (
    lab[k] for k in ("run", "incus", "admin", "root", "client", "sudo", "yes")
)
publisher = Path("/persist/etc/incus-events")
dns = "kafka.example.ts.net"
topics = {f"incus.{name}.v1" for name in
          "health resources storage backup deployment operations inventory".split()}


def prepare(metadata, rootfs):
    assert not json.loads(incus("list", "--format=json"))
    assert not publisher.exists()
    assert json.loads(Path("/etc/incus-events.json").read_text())["broker"] is None
    assert not list((admin / "vault").glob("*"))
    # Use the synthetic console's independent machine pin and emulate MagicDNS.
    pin = admin / ".config/backup-admin/profile.json.machine-id"
    run("install", "-o", "admin", "-m", "0600", "/etc/machine-id", pin)
    run("mkdir", "-p", "/persist")
    hosts = Path("/etc/hosts")
    local = hosts.with_name("hosts.kafka-lab")
    local.write_text(hosts.read_text() + f"\n10.78.0.2 {dns}\n")
    local.chmod(0o644)
    local.replace(hosts)
    # The nested ZFS pool is only 8 GiB. Keep the guest contract but scale
    # down the blank persistence volume and root quotas for this fixture.
    checkout = root / "checkout"
    guest = checkout / "guests/kafka"
    guest.mkdir()
    (guest / "deployment.nix").write_text("""{
  schema = 2;
  instance_type = "container";
  profile = "default";
  root_size = "4GiB";
  volumes.persist = { pool = "fast"; size = "1GiB"; };
  nesting = false; cpu = "1"; memory = "2GiB";
  health = [ [ "/run/current-system/sw/bin/kafka-deployment-health" ] ];
  backup = { mode = "scheduled"; windows = [ "night" ]; retention.daily = 7; };
  upgrade = { mode = "automatic"; allow = "minor"; };
}
""")
    (guest / "VERSION").write_text("5.0.0\n")
    run("chown", "-R", "nobody", guest)
    git = ["runuser", "-u", "nobody", "--", "git", "-C", checkout]
    run(*git, "add", "guests/kafka")
    run(*git, "-c", "user.name=Lab", "-c", "user.email=lab@example.invalid",
        "commit", "-qm", "Synthetic Kafka guest")
    rev = run(*git, "rev-parse", "HEAD")
    incus("image", "import", metadata, rootfs, "--alias", "kafka-latest",
          "user.service.version=5.0.0", "user.service.artifact-1=verified",
          "user.service.kind=kafka", "user.service.repository=lab/fixture",
          "user.service.revision=" + rev, "user.service.attested=" + rev)
    image, = [image for image in json.loads(incus("image", "list", "--format=json"))
              if any(alias["name"] == "kafka-latest" for alias in image["aliases"])]
    return image["fingerprint"]


def guest(program, *args):
    return incus("exec", "kafka", "--", "/run/current-system/sw/bin/" + program, *args)


def create(image):
    assert image in lab["execute"]("create", "kafka", image, "--plan")
    t = client("create", "kafka", image)
    sudo(t)
    yes(t, b"Allow signed enrollment")
    yes(t, b"and escrow its recovery material")
    yes(t, b"Apply this restricted writer change")
    t.read(b"Escrow readback and recovery verified.", 240)
    sudo(t)
    t.read(b"Verified backup-evidence-")
    t.read(b"Open credential setup")
    t.answer("n")
    t.finish(allow_setup=True)
    assert t.proc.returncode == 3
    assert incus("config", "get", "kafka", "volatile.base_image") == image
    lab["c"]["check_inventory"]("kafka", 1)
    print("PASS provisioning, first Borg recovery pair and evidence readback", flush=True)


def interrupt_enrollment():
    # Simulate an enrolled tailnet node with no publisher. The operator
    # declines issuance before any credential changes or publisher activation.
    t = client("setup", "kafka")
    sudo(t)
    yes(t, b"Enroll tailscale on kafka")
    t.read(b"Configure Kafka and capture enrolled state")
    t.answer("n")
    t.read(b"Cancelled.")
    assert t.proc.wait(timeout=30) != 0
    os.close(t.fd)
    guest("test", "-f", "/persist/tailscale/tailscaled.state")
    guest("test", "!", "-e", "/persist/kafka/hostname")
    ca = Path("/var/lib/kafka-test.pem")
    ca.write_text(guest("cat", "/persist/kafka/fixture.pem") + "\n")
    ca.chmod(0o644)
    assert not publisher.exists()
    assert not Path("/var/lib/incus-backup/journals/.lifecycle").exists()
    print("PASS cancelled setup leaves the broker private", flush=True)


def setup(renew):
    t = client("setup", "kafka", *(["scram"] if renew else []))
    sudo(t)
    yes(t, b"Configure Kafka and capture enrolled state")
    t.read(b"Kafka enrolled, recovery point verified and host publishing enabled.", 600)
    t.finish()
    run("deploy", "health", "kafka")
    run("backup", "doctor", "kafka")
    lab["c"]["check_inventory"]("kafka", 3 if renew else 2)
    assert json.loads(guest("guest-health", "--json"))["status"] == "healthy"
    guest("kafka-health")
    serve = json.loads(guest("tailscale", "serve", "status", "--json"))
    assert serve["TCP"]["9092"] == {"TCPForward": "127.0.0.1:19093", "TerminateTLS": dns}
    assert (publisher / "hostname").read_text().strip() == dns
    assert (publisher / "password").stat().st_mode & 0o077 == 0
    cluster = guest("grep", "^cluster.id=", "/persist/kafka/kraft/meta.properties")
    return cluster, credentials()


def credentials():
    return (publisher / "username").read_text(), (publisher / "password").read_bytes()


def probe(pair, allowed):
    user, password = pair
    # Exercise the advertised DNS address through the TLS frontend.
    with tempfile.TemporaryDirectory(dir="/run") as path:
        for key, value in (("hostname", dns.encode()), ("username", user.encode()),
                           ("password", password)):
            (Path(path) / key).write_bytes(value)
        proc = subprocess.run(["events", "_doctor"], capture_output=True, timeout=20,
                              env={**os.environ, "CREDENTIALS_DIRECTORY": path})
    assert (proc.returncode == 0) == allowed, user


def publish():
    run("events", "doctor")
    run("events", "publish")
    status = json.loads(run("events", "status", "--json"))
    assert {row["topic"] for row in status} == topics
    assert all(row["timer"] == "active" and row["result"] in ("publishing", "success")
               for row in status), status
    offsets = guest("kafka-get-offsets.sh", "--bootstrap-server", "127.0.0.1:19092")
    high = {topic: int(offset) for topic, offset in
            re.findall(r"^(incus\.[a-z]+\.v1):0:(\d+)$", offsets, re.M)}
    assert high.keys() == topics and min(high.values()) > 0, high
    print("PASS all seven topics published over TLS and SCRAM", high, flush=True)
    return high


def second_identity():
    # Present a different synthetic WhoIs record on the same isolated bridge.
    local = credentials()
    guest("touch", "/run/second-host")
    try:
        with socket.create_connection(("10.78.0.2", 9094), timeout=30) as conn:
            conn.sendall(b"-")
            line = conn.makefile("rb").readline(128)
            user, password = line.strip().split()
            assert re.fullmatch(rb"publish-[0-9a-f]{32}-a", user)
            candidate = user.decode(), password
            probe(candidate, True)
            conn.sendall(b"-")
            assert conn.recv(1) == b"+"
        probe(candidate, False)
        probe(local, True)
    finally:
        guest("rm", "/run/second-host")
    print("PASS independent publisher, aborted rotation and original host access")


def remote_publisher():
    before = credentials()
    t = client("setup", "kafka", "--publisher")
    sudo(t)
    yes(t, b"Enroll this host to publish")
    t.finish(180)
    probe(before, False)
    probe(credentials(), True)
    print("PASS standalone publisher enrollment")


if __name__ == "__main__":
    metadata, rootfs = sys.argv[1:]
    create(prepare(metadata, rootfs))
    assert "10.78.0.2/" in guest("ip", "-o", "-4", "addr", "show", "dev", "eth0")
    interrupt_enrollment()
    identity, first = setup(False)
    probe(first, True)
    probe((first[0], b"x" * 64), False)
    before = publish()
    renewed, second = setup(True)
    assert identity == renewed and first[0] != second[0] and first[1] != second[1]
    probe(first, False)
    probe(second, True)
    run("systemctl", "start", "incus-events-rotate.service")
    assert credentials() == second
    os.utime(publisher / "password", (1, 1))
    run("systemctl", "start", "incus-events-rotate.service")
    third = credentials()
    assert first[0] == third[0] and first[1] != third[1]
    probe(second, False)
    probe(first, False)
    probe(third, True)
    after = publish()
    assert all(after[topic] > before[topic] for topic in topics)
    print("PASS manual and scheduled SCRAM rotation preserved cluster and rejected old passwords")
    remote_publisher()
    second_identity()
