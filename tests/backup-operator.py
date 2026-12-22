"""Exercise the installed consoles with a PTY, synthetic vault and encrypted signup."""
import base64
import json
import os
from pathlib import Path
import pty
import secrets
import select
import subprocess
import sys
import tempfile
import time


def check(argv, data=b""):
    return subprocess.run(argv, input=data, capture_output=True, check=True).stdout


def transport():
    assert sys.argv[1:3] == ["ssh", "admin@fixture"]
    assert sys.argv[-5:] == ["_remote", "lab", "fleet", "bootstrap", "photos"]
    assert "-a" in sys.argv and "SSH_AUTH_SOCK" not in os.environ
    identity = check(["age-keygen"])
    key = check(["age-keygen", "-y"], identity).decode().strip()
    print("BACKUP/1 immich photos", key, flush=True)
    packet = base64.b64decode(input(), validate=True)
    Path("packet").write_bytes(packet)
    signup = json.loads(check(["age", "-d", "-i", "-", "packet"], identity))
    password = Path("secret").read_text()
    assert password.encode() not in packet
    assert signup == dict(name="admin", email="admin@example.invalid", password=password)
    Path("confirmed").touch()


def vault():
    args = sys.argv[1:]
    document = Path("document")
    if args == ["read", "--no-newline", "op://test/item/password"]:
        sys.stdout.write(Path("secret").read_text())
    elif args[:2] == ["item", "list"]:
        item = dict(id="i"*26, vault={"id":"v"*26}, category="DOCUMENT", title="backup-admin-profile.json")
        print(json.dumps([item] if document.exists() else []))
    elif args[:2] == ["document", "create"]:
        with document.open("xb") as f:
            f.write(sys.stdin.buffer.read())
    elif args[:3] == ["document", "get", "i"*26]:
        sys.stdout.buffer.write(document.read_bytes())
    else:
        raise SystemExit(1)


def interact(argv, answers, success=True):
    master, slave = pty.openpty()
    child = subprocess.Popen(argv, stdin=slave, stdout=slave, stderr=slave)
    os.close(slave)
    output = b""
    pending = list(answers)
    deadline = time.monotonic()+30
    try:
        while time.monotonic() < deadline:
            if select.select([master], [], [], .1)[0]:
                try:
                    data = os.read(master, 4096)
                except OSError:
                    break
                if not data:
                    break
                output += data
                if pending and pending[0][0] in output:
                    os.write(master, pending.pop(0)[1]+b"\n")
        assert (child.wait(3) == 0) == success and not pending
        assert Path("secret").read_bytes() not in output
    finally:
        os.close(master)
        if child.poll() is None:
            child.kill()
            child.wait()


def suite(bins):
    with tempfile.TemporaryDirectory() as work:
        os.chdir(work)
        os.environ.update(HOME=work, PATH=work+":"+os.environ["PATH"], SSH_AUTH_SOCK="never-forward")
        for name in ["op", "tailscale"]:
            tool = Path(name)
            tool.write_bytes(f"#!{sys.executable}\n".encode() + Path(__file__).read_bytes())
            tool.chmod(0o700)
        key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI"
        trust = dict(host="lab", storage="box@fixture", signer=key+"A"*43,
                     pin22=key+"B"*43, pin23=key+"C"*43, vault="v"*26)
        profile = dict(trust=trust, storageKey=key+"D"*43, hostAddress="fixture", maintenanceItem="m"*26)
        Path("profile").write_text(json.dumps(profile))
        Path("secret").write_text(secrets.token_hex(32))
        escrow = [bins/"backup", "--profile", "profile", "profile", "escrow"]
        for _ in range(2):
            interact(escrow, [(b"[y/N]", b"y")])
            assert Path("document").read_bytes().startswith(b'{\n  "')
            assert json.loads(Path("document").read_bytes()) == profile
        Path("document").write_text("{}")
        interact(escrow, [(b"[y/N]", b"y")], False)
        assert Path("document").read_text() == "{}"
        interact([bins/"deploy", "--profile", "profile", "setup", "photos", "--admin"],
                 [(b"email >", b"admin@example.invalid"), (b"1Password reference", b"op://test/item/password"),
                  (b"[y/N]", b"y")])
        assert Path("confirmed").exists()


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "tailscale":
        transport()
    elif Path(sys.argv[0]).name == "op":
        vault()
    else:
        suite(Path(sys.argv[1]).resolve())
