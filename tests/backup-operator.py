"""Exercise the installed consoles with a PTY, synthetic vault and encrypted signup."""
import base64
import hashlib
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


def fleet_transport():
    host = sys.argv[2].removeprefix("admin@")
    assert host in ("lab", "cloud") and "SSH_AUTH_SOCK" not in os.environ
    identity = ("1" if host == "lab" else "2") * 32
    mode = Path("mode").read_text()
    if "/etc/machine-id" in sys.argv[-1]:
        if host == "cloud" and mode == "offline":
            raise SystemExit(255)
        print("admin", host, "f"*32 if mode=="wrong" else identity, sep="\n")
        print(json.dumps(dict(protocol=2 if mode=="outdated" else 1, host=host)))
        return
    args = sys.argv[sys.argv.index("/run/current-system/sw/bin/backup")+1:]
    assert args[1] == host + ":" + identity
    if args[0] == "_query":
        if mode == "interrupt":
            if "-n" in sys.argv:
                print("sudo: password needed", file=sys.stderr)
            raise SystemExit(1)
        print("FLEET/1")
        rows = [{"name": "photos"}] if mode == "duplicate" or host == "cloud" else []
        print(json.dumps({"ok":True,"data":rows if args[-1]=="--json" else "host data"}))
    else:
        assert args[0] in ("_remote","_plain")
        Path("routed").write_text(" ".join([host]+args[2:]))


def routes(bins, source):
    deploy, backup = bins/"deploy", bins/"backup"
    path = source/"fleet.json"
    fleet = json.loads(path.read_text())
    move = [deploy, "migrate", "photos", "--from", "cloud", "--to", "lab"]
    assert b"Cutover is unavailable" in interact(move, [], False)
    assert b"different machines" in interact(move[:-1]+["cloud", "--plan"], [], False)
    for mode in ("offline", "duplicate", "wrong", "interrupt"):
        Path("mode").write_text(mode)
        result = interact(move+["--plan"], [], False)
        assert b"Cannot verify every host" in result or b"stale service placement" in result, result
        assert not Path("routed").exists()
    fleet["hosts"][1]["aliases"] = ["remote"]
    path.write_text(json.dumps(fleet))
    stale = interact([deploy,"host","recover","remote","--plan"], [], False)
    assert b"Fleet differs from signed placement history" in stale
    mode = Path("mode")
    mode.write_text("ok")
    for tool in (deploy, backup):
        results = json.loads(check([tool,"status","--json"]))
        assert list(results["hosts"]) == ["cloud","lab"]
        assert all(r["ok"] for r in results["hosts"].values())
    for args in ([deploy,"create","photos"],[backup,"run"],[deploy,"upgrade","--all"],
                 [backup,"follow","123456"],[backup,"-H","lab","--profile","lab.json","run"]):
        interact(args, [], False)
    for scenario in ("duplicate","offline","wrong","outdated","interrupt"):
        mode.write_text(scenario)
        interact([backup,"run","photos"], [], False)
        assert not Path("routed").exists()
    mode.write_text("offline")
    partial = subprocess.run([deploy,"status","--json"], capture_output=True)
    hosts = json.loads(partial.stdout)["hosts"]
    assert partial.returncode and hosts["lab"]["ok"] and not hosts["cloud"]["ok"]
    mode.write_text("ok")
    interact([backup,"run","photos"], [])
    assert Path("routed").read_text() == "cloud run photos"
    interact([deploy,"host","doctor","remote"], [])
    assert Path("routed").read_text() == "cloud fleet host doctor"
    interact([backup,"-H","lab","follow","123456"], [])
    assert Path("routed").read_text() == "lab follow 123456"
    fleet["placements"]["photos"]="lab"
    path.write_text(json.dumps(fleet))
    interact([deploy,"upgrade","photos"], [], False)
    assert Path("routed").read_text() == "lab follow 123456"


def transport():
    if sys.argv[2] != "admin@fixture":
        return fleet_transport()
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
    titles = {
        "i"*26: "backup-admin-profile-lab.json",
        "a"*26: "incus-fleet-00000001.json",
        "b"*26: "incus-fleet-00000002.json",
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


def fleet(bins, profile):
    # Use a real isolated signing agent with two throwaway identities.
    for key in ("signer", "storage"):
        check(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", key])
    os.environ["SSH_AUTH_SOCK"] = str(Path("agent.sock").resolve())
    agent = subprocess.Popen(["ssh-agent", "-D", "-a", os.environ["SSH_AUTH_SOCK"]],
                             stdout=subprocess.DEVNULL)
    try:
        for _ in range(100):
            if Path("agent.sock").is_socket():
                break
            time.sleep(.02)
        check(["ssh-add", "signer", "storage"])
        run_fleet(bins, profile)
    finally:
        agent.terminate()
        agent.wait(timeout=5)


def run_fleet(bins, profile):
    source = Path.home()/".config/backup-admin"
    source.mkdir(parents=True, exist_ok=True)
    profile["trust"]["signer"] = Path("signer.pub").read_text().strip()
    profile["storageKey"] = Path("storage.pub").read_text().strip()
    hosts = []
    for n, host in enumerate(("lab", "cloud"), start=1):
        hosts.append(dict(host=host, aliases=[], machineId=str(n)*32, profile=host+".json"))
        cfg = dict(profile, hostAddress=host, trust=dict(profile["trust"], host=host))
        (source/(host+".json")).write_text(json.dumps(cfg))
    cmd = [bins/"deploy", "hosts"]
    previous = None
    for n, location in enumerate(("lab", "cloud"), start=1):
        inventory = dict(version=1, hosts=hosts, placements={"photos":location})
        (source/"fleet.json").write_text(json.dumps(inventory))
        interact(cmd+["escrow"], [(b"[y/N]", b"y")])
        interact(cmd+["escrow"], [])
        doc = Path(f"incus-fleet-{n:08}.json")
        envelope = json.loads(doc.read_bytes())
        body = envelope["message"]["body"]
        assert body["previous"] == previous and body["snapshot"]["fleet"] == inventory
        canonical = json.dumps(envelope, sort_keys=True, separators=(",", ":")).encode()
        previous = hashlib.sha256(canonical).hexdigest()
        assert json.loads((source/".fleet-head").read_text()) == previous

    # A lost host never participates in planning. The mock has no recovery
    # records. The cloud placement must be reported as unprotected.
    plan = [bins/"deploy", "host", "recover"]
    Path("mode").write_text("offline")
    interact(plan+["cloud"], [], False)
    assert b"no host connection" in interact(plan+["lab","--plan"], [])
    missing = interact(plan+["cloud","--plan"], [], False)
    assert b"BLOCKED  photos" in missing and b"no usable active point" in missing
    assert not Path("routed").exists()

    # Import has only the public signer anchor and mocked vault access.
    os.environ.update(HOME=str(Path("clean").resolve()), SSH_AUTH_SOCK="unavailable")
    Path("signer").unlink()
    Path("storage").unlink()
    dest = Path.home()/".config/backup-admin"
    restore = cmd+["import", "v"*26, "signer.pub"]
    interact(restore+["0"*64], [], False)
    assert not (dest/"fleet.json").exists()
    good = doc.read_bytes()
    doc.unlink()
    interact(restore+[previous], [], False)
    assert not (dest/"fleet.json").exists()
    body["snapshot"]["fleet"]["placements"]["photos"] = "lab"
    doc.write_text(json.dumps(envelope))
    interact(restore+[previous], [], False)
    assert not (dest/"fleet.json").exists()
    doc.write_bytes(good)
    interact(restore+[previous], [(b"[y/N]", b"y")])
    for name in ("fleet.json", "lab.json", "cloud.json"):
        assert json.loads((dest/name).read_bytes()) == json.loads((source/name).read_bytes())
    assert json.loads((dest/".fleet-head").read_text()) == previous
    routes(bins, dest)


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
            assert Path("backup-admin-profile-lab.json").read_bytes().startswith(b'{\n  "')
            assert json.loads(Path("backup-admin-profile-lab.json").read_bytes()) == profile
        Path("backup-admin-profile-lab.json").write_text("{}")
        interact(escrow, [(b"[y/N]", b"y")], False)
        assert Path("backup-admin-profile-lab.json").read_text() == "{}"
        interact([bins/"deploy", "--profile", "profile", "setup", "photos", "--admin"],
                 [(b"email >", b"admin@example.invalid"), (b"1Password reference", b"op://test/item/password"),
                  (b"[y/N]", b"y")])
        assert Path("confirmed").exists()
        fleet(bins, profile)


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "tailscale":
        transport()
    elif Path(sys.argv[0]).name == "op":
        vault()
    else:
        suite(Path(sys.argv[1]).resolve())
