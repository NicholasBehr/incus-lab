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
    if sys.argv[-1] == "--json":
        assert "-T" in sys.argv and "-n" in sys.argv and "_plain" in sys.argv
        assert "-a" in sys.argv and "SSH_AUTH_SOCK" not in os.environ
        print(json.dumps(sys.argv[sys.argv.index("_plain")+2:]))
        return
    if "host" in sys.argv:
        assert "-a" in sys.argv and "SSH_AUTH_SOCK" not in os.environ
        Path("routed").write_text(" ".join(sys.argv[sys.argv.index("_remote")+1:]))
        return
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
    titles = {
        "i"*26: "backup-admin-profile-lab.json",
    }
    if args == ["read", "--no-newline", "op://test/item/password"]:
        sys.stdout.write(Path("secret").read_text())
    elif args == ["read", f"op://{'v'*26}/{'m'*26}/public key"]:
        sys.stdout.write(Path("storage.pub").read_text())
    elif args[:2] == ["item", "list"]:
        print(json.dumps([
            dict(id=key, vault={"id":"v"*26}, category="DOCUMENT", title=title)
            for key, title in titles.items() if Path(title).exists()
        ]))
    elif args[:2] == ["document", "create"]:
        title = args[args.index("--title")+1]
        assert title in titles.values() and args[args.index("--file-name")+1] == title
        payload = sys.stdin.buffer.read()
        assert payload.startswith(b'{\n  "') and payload.endswith(b"\n")
        with Path(title).open("xb") as f:
            f.write(payload)
    elif args[:2] == ["document", "get"]:
        sys.stdout.buffer.write(Path(titles[args[2]]).read_bytes())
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
        assert Path("secret").read_bytes() not in output
        assert (child.wait(3) == 0) == success and not pending, output[-1000:]
        return output
    finally:
        os.close(master)
        if child.poll() is None:
            child.kill()
            child.wait()


def suite(bins):
    with tempfile.TemporaryDirectory() as work:
        os.chdir(work)
        os.environ.pop("NO_COLOR", None)
        os.environ["TERM"] = "xterm"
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
            assert Path("backup-admin-profile-lab.json").read_bytes().startswith(b'{\n  "')
            assert json.loads(Path("backup-admin-profile-lab.json").read_bytes()) == profile
        Path("backup-admin-profile-lab.json").write_text("{}")
        interact(escrow, [(b"[y/N]", b"y")], False)
        assert Path("backup-admin-profile-lab.json").read_text() == "{}"
        interact([bins/"deploy", "--profile", "profile", "setup", "photos", "--admin"],
                 [(b"email >", b"admin@example.invalid"), (b"1Password reference", b"op://test/item/password"),
                  (b"[y/N]", b"y")])
        assert Path("confirmed").exists()
        host = [bins/"deploy", "--profile", "profile", "host"]
        for tool, action in [("backup", "doctor"), ("deploy", "status"), ("deploy", "images")]:
            args = [action, "--json"]
            response = check([bins/tool, "--profile", "profile", *args])
            assert json.loads(response) == (["fleet"] if tool == "deploy" else []) + args
        invalid = interact([bins/"backup", "--profile", "profile", "inventory", "--invalid"], [], False)
        assert b"backup:" in invalid and b"1Password SSH" not in invalid
        interact(host + ["doctor"], [])
        assert Path("routed").read_text() == "lab fleet host doctor"
        Path("routed").unlink()
        assert b"deploy host setup" in interact(host + ["upgrade", "--plan"], [], False)
        pin = Path("profile.machine-id")
        pin.write_text("malformed")
        interact(host + ["upgrade", "--plan"], [], False)
        assert not Path("routed").exists()
        pin.write_text("1"*32)
        for action in ("pause", "resume", "upgrade --plan", "upgrade --trial", "upgrade --trial --plan"):
            interact(host + action.split(), [])
            assert Path("routed").read_text() == "lab:"+"1"*32+" fleet host "+action


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "tailscale":
        transport()
    elif Path(sys.argv[0]).name == "op":
        vault()
    else:
        suite(Path(sys.argv[1]).resolve())
