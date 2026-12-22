"""Disposable maintenance-p78 container only. Use synthetic trust and a local relay."""
import json
import os
from pathlib import Path
import pty
import socket
import shutil
import pwd
import runpy
import subprocess
import sys
import time

fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-signing.py")))
run, encode, signed, verify = (fixture[k] for k in ("run", "encode", "signed", "verify"))
decode = json.loads


def save(path, value):
    path.write_bytes(encode(value))


def known(trust, port):
    return f"[{trust['storage'].split('@')[1]}]:{port} {trust[f'pin{port}']}\n"


def receive(stream):
    return decode(stream.readline(262145))


def send(stream, message):
    stream.write(encode(message) + b"\n")
    stream.flush()


os.umask(0o077)
host = socket.gethostname()
if not __debug__ or host != "maintenance-p78" or os.geteuid() != 0:
    raise SystemExit("expected the isolated maintenance fixture")
base = Path("/var/lib/incus-backup")
config = Path("/etc/backup-guests-instances.json")
marker = base / "journals/.lifecycle"
sid = "a"*32
repo = "b"*64
credentials = Path("/var/lib/incus-backup-credentials") / sid
signer = Path("/root/lab-signer")


def key(path):
    run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", path])
    return " ".join(Path(str(path) + ".pub").read_text().split()[:2])


def setup():
    if any(p.exists() for p in (base, config, credentials.parent, signer)):
        raise SystemExit("requires a fresh lab")
    run(["useradd", "-M", "admin"])
    records = base / "instances"
    records.mkdir(parents=True)
    credentials.mkdir(parents=True)
    trust = dict(host=host, storage="box@fixture.invalid", signer=key(signer), vault="v"*26,
                 pin22=key(Path("/root/p22")), pin23=key(Path("/root/p23")))
    save(config, dict(workers=1, bbr=False, incremental=False,
                      windows=dict(night="00", morning="06", afternoon="12", evening="18"),
                      enrollment=dict(trust=trust, adoptExisting=[])))
    save(records / (sid + ".json"), dict(schema=1, name="fixture", id=sid, kind="app",
         uuid="fixture-id", volumes=[], repo=repo, endpoint=trust["storage"], retired=False, attested=True))
    req = dict(v=1, trust=trust, name="fixture", id=sid, operation="c"*64,
               challenge="d"*64, writer=key(credentials / "ssh-key"), source="lab/app",
               revision="e"*40, image="f"*64, kind="app", existing=None,
               expires=int(time.time())+1800)
    body = dict(request=req, repository=repo, archive="1"*64, before=-1, after=5,
                issued=int(time.time()), item="i"*26, recipient="age1pq1"+"a"*1952)
    save(credentials / "receipt.json", signed("receipt", body, signer))
    (credentials / "operation").write_text(req["operation"])
    (credentials / "repository-id").write_text(repo)
    (credentials / "known-hosts").write_text(known(trust, 23))


def retire():
    # Rebind this synthetic fixture to two loopback-only SSH listeners.
    record = base / "instances" / (sid + ".json")
    cfg = decode(config.read_bytes())
    trust = cfg["enrollment"]["trust"]
    trust["storage"] = "box@127.0.0.1"
    save(config, cfg)
    save(record, dict(decode(record.read_bytes()), retired=True, endpoint=trust["storage"]))
    receipt = credentials / "receipt.json"
    body = verify(decode(receipt.read_bytes()), "receipt", trust["signer"])
    body["request"]["trust"] = trust
    save(receipt, signed("receipt", body, signer))
    (credentials / "known-hosts").write_text(known(trust, 23))
    for user in ("sshd", "box"):
        try:
            pwd.getpwnam(user)
        except KeyError:
            run(["useradd", "-r", "-M", "-d", "/var/empty", "-s", "/bin/sh", "-p", "*", user])
    for port in (22, 23):
        conf = Path(f"/root/sshd-{port}.conf")
        conf.write_text(f"ListenAddress 127.0.0.1\nPort {port}\nHostKey /root/p{port}\n"
                        f"PidFile /root/sshd-{port}.pid\nAllowUsers box\n"
                        "AuthorizedKeysFile none\nPasswordAuthentication no\n"
                        "KbdInteractiveAuthentication no\nDisableForwarding yes\n")
        subprocess.run([shutil.which("sshd"), "-f", conf], check=True)


def attempt(interrupt, mode="audit"):
    master, slave = pty.openpty()
    with subprocess.Popen(["backup-guests", "maintenance", mode, sid],
                          stdin=slave, stdout=slave) as process:
        path = Path("/run/backup-enroll/fixture")
        for _ in range(200):
            if path.exists() or process.poll() is not None:
                break
            time.sleep(.05)
        assert path.exists() and marker.exists()
        blocked = subprocess.run(["backup-guests", "with-lock", "--", "true"], capture_output=True)
        assert blocked.returncode and b"already locked" in blocked.stderr
        with subprocess.Popen(["runuser", "-u", "admin", "--", shutil.which("backup-enroll-relay"), "fixture"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as relay:
            hello = receive(relay.stdout)
            assert hello["mode"] == mode and hello["service"] == sid and hello["repository"] == repo
            if not interrupt:
                body = dict(challenge=hello, evidence="5"*64)
                send(relay.stdin, signed("maintenance-release", body, signer))
                assert receive(relay.stdout) == dict(released=body["evidence"])
            relay.stdin.close()
            relay.wait(timeout=10)
        assert bool(process.wait(timeout=10)) == interrupt
    os.close(master)
    os.close(slave)
    assert marker.exists() == interrupt
    if interrupt:
        for args in (["with-lock", "--", "true"], ["resolve-lifecycle", "wrong"]):
            assert subprocess.run(["backup-guests", *args], capture_output=True).returncode
            assert marker.exists()
        print("Interrupted, competing operation and wrong resolution refused", decode(marker.read_bytes()))
    else:
        saved = decode((credentials / "last-maintenance.json").read_bytes())
        assert verify(saved, "maintenance-release", hello["trust"]["signer"]) == body
        run(["backup-guests", "with-lock", "--", "true"])
        print("Fresh signed session succeeded, evidence persisted and lock released")


stage, = sys.argv[1:]
if stage == "setup":
    setup()
    attempt(True)
elif stage == "interrupt" and not marker.exists():
    attempt(True)
elif stage == "retire" and not marker.exists():
    retire()
    attempt(False, "revoked")
elif stage == "finish" and not marker.exists():
    attempt(False)
else:
    raise SystemExit("inspect the exact lifecycle marker before proceeding")
