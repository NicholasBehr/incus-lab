"""Single-terminal drill on the disposable nested loopback fixture only."""
import fcntl
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import shutil
import subprocess
import sys

fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
run, incus, admin, root, auth, Terminal = (fixture[k] for k in
    ("run", "incus", "admin", "root", "auth", "Terminal"))
if (not __debug__ or os.geteuid() or not Path("/etc/incus-backup-synthetic-host-lab").exists()
        or run("hostname","-s") != "backup-guests-lab"
        or json.loads(Path("/etc/backup-guests-instances.json").read_bytes())["enrollment"]["trust"]["storage"]
        != "box@127.0.0.1"):
    raise SystemExit("disposable signed loopback fixture required")
os.umask(0o077)
binary = Path(shutil.which("backup-admin")).resolve().with_name("backup")
assert binary.is_file()
password = root/"sudo-fixture"


def setup():
    assert not password.exists()
    # Local, disposable login only. Exercise a real SSH PTY, sudo and UID-checked
    # relay. Tailscale discovery and 1Password are the only simulated clients.
    password.write_text(secrets.token_hex(16))
    run("chpasswd", data="admin:"+password.read_text()+"\n")
    run("usermod","-aG","wheel","admin")
    pub = fixture["key"](admin/"login")
    run("chown","admin",admin/"login")
    (admin/"authorized").write_text(pub+"\n")
    (admin/"authorized").chmod(0o644)
    pin = fixture["key"](root/"login-host")
    (admin/"known").write_text("[127.0.0.1]:2222 "+pin+"\n")
    (admin/"known").chmod(0o644)
    conf = root/"login-sshd"
    conf.write_text(f"""ListenAddress 127.0.0.1
Port 2222
HostKey {root}/login-host
PidFile {root}/login-pid
AuthorizedKeysFile {admin}/authorized
PasswordAuthentication no
DisableForwarding yes
AllowUsers admin
""")
    run(shutil.which("sshd"),"-f",conf,"-E",root/"login-log")
    fixture["script"](admin/"tailscale",'''#!/bin/sh
set -eu
test "$1" = ssh && test "$2" = admin@fixture || exit 2
shift 2
exec ssh -F /dev/null -i "$HOME/login" -oIdentitiesOnly=yes -oUserKnownHostsFile="$HOME/known" -p 2222 admin@127.0.0.1 "$@"
''')
    run("chown","box",auth.parent,auth)
    auth.chmod(0o600)
    # The Storage Box starts both SSH and SFTP in /home.
    config = root/"sshd23"
    sftp = Path(shutil.which("sshd")).resolve().parents[1]/"libexec/sftp-server"
    assert sftp.is_file()
    config.write_text(config.read_text().replace("internal-sftp",str(sftp)))
    run("kill","-HUP",(root/"pid23").read_text().strip())


def client(*args):
    return Terminal("runuser","-u","admin","--",admin/"start",binary,*args)


def sudo(t):
    t.read(b"password for admin:",180)
    t.answer(password.read_text())


def yes(t, marker=b"[y/N]", timeout=180):
    t.read(marker, timeout)
    t.answer("y")


def enroll(service):
    t = client("enroll", service)
    sudo(t)
    yes(t, b"Allow signed enrollment")
    yes(t, b"and escrow its recovery material")
    if not any(("/home/borg/" + service + "-") in line for line in auth.read_text().splitlines()):
        yes(t, b"Apply this restricted writer change")
    t.read(b"Escrow readback and recovery verified.",240)
    yes(t, b"Running guests briefly stop.")
    t.read(b"3/3  Confirm remote recovery pair",600)
    t.finish()
    assert incus("config","get",service,"volatile.uuid") == (root/(service+".uuid")).read_text()
    assert incus("exec",service,"--","cat","/persist-data/marker")=="kept"
    print("Signed onboarding and first host job passed",service,flush=True)


def jobs(service):
    t = client("run",service,"--detach")
    sudo(t)
    yes(t)
    t.finish()
    job = re.search(rb"Job ([a-f0-9]{16})",t.buffer)[1].decode()
    assert job in run("backup","jobs")
    run("backup","follow",job)
    assert "completed" in run("backup","jobs")
    t = client("verify",service,"--compare")
    sudo(t)
    t.finish(300)
    assert "completed" in run("backup","jobs")
    print("Detached capture, local follow and remote comparison passed",service)


def rotate(service):
    t = client("rotate-writer",service)
    yes(t, b"Start writer rotation")
    sudo(t)
    yes(t, b"Prepare a replacement")
    yes(t,b"Apply this restricted writer change")
    yes(t,b"Check denial on both ports?")
    t.finish(300)
    run("backup-guests","doctor",service)
    print("Restricted writer rotation passed",service)


def audit(service, action):
    t = client(action,service)
    sudo(t)
    if action=="revoked":
        yes(t,b"Apply this restricted writer change")
        yes(t,b"Check denial on both ports?")
    for marker in (b"Add holds",b"Approve removals",b"Full data check",b"Restore drill",b"Free storage",b"Required reserve"):
        t.read(marker)
        t.answer("")
    yes(t,b"Sign the ")
    t.finish()
    assert not Path("/var/lib/incus-backup/journals/.lifecycle").exists()
    print("Signed",action,"released",service)


def restore(service,t=None,primary="old",secondary="kept"):
    t = t or client("recover-host")
    catalog = t.read(b"Select rows")
    row = re.search(r"^\s*(\d+)\s+"+service+r"\s+",catalog,re.M)[1]
    t.answer(row)
    yes(t,b"Authorize credential import")
    sudo(t)
    yes(t,b"Start recovery for")
    yes(t,b"Apply this restricted writer change")
    sudo(t)
    yes(t,b"Proceed to interactive restore")
    sudo(t)
    yes(t)
    t.finish(900)
    assert incus("exec",service,"--","cat","/persist/marker") == primary
    assert incus("exec",service,"--","cat","/persist-data/marker") == secondary
    if service.endswith("virtual-machine"):
        for mount in ("/persist","/persist-data"):
            assert incus("exec",service,"--","findmnt","-n","-o","FSTYPE","--mountpoint",mount)=="virtiofs"
    run("backup-guests","doctor",service)
    print("Both volumes and the exact root recovered",service)


def deploy():
    service = "hostlab-restore-sibling"
    image = fixture["build_image"]("container","one")
    t = client("deploy","create",service,image,"--plan")
    sudo(t)
    t.finish()
    assert not json.loads(incus("list",service,"--format=json"))
    t = client("deploy","create",service,image)
    sudo(t)
    yes(t,b"Allow signed enrollment")
    yes(t,b"and escrow its recovery material")
    yes(t,b"Apply this restricted writer change")
    t.read(b"Escrow readback and recovery verified.",240)
    def defer(t):
        t.read(b"Open credential setup")
        t.answer("n")
    fixture["finish_create"](service,t,defer)
    run("backup-guests","doctor",service)
    print("New deployment received an independent repository")


def cancellation():
    service = "hostlab-restore-container"
    def points():
        return json.loads(run("backup-guests","history",service,"--json"))
    before = points()
    with Path("/var/lib/incus-backup/journals/.lock").open("r") as lock:
        fcntl.flock(lock,fcntl.LOCK_EX | fcntl.LOCK_NB)
        t = Terminal("backup","run",service,"--detach")
        yes(t)
        t.finish()
        job = re.search(rb"Job ([a-f0-9]{16})",t.buffer)[1].decode()
        run("backup","cancel",job)
        verify = run("backup","verify",service,"--detach").split()[1]
        run("backup","cancel",verify)
    for ident in (job,verify):
        result = subprocess.run(["backup","follow",ident],capture_output=True)
        assert result.returncode != 0
    assert points()==before
    run("backup","verify",service)
    print("Cancelled queued jobs. No new point and the next full verification passed.")


def drift():
    service = "hostlab-restore-sibling"
    volume = service+"-persist"
    before = json.loads(incus("list",service,"--format=json"))[0]["config"]["volatile.uuid"]
    t = Terminal("deploy-guest","remove","prod",service)
    t.read(b"Apply these changes and remove?")
    run("backup-guests","with-lock","--","incus","--project","prod","storage","volume",
        "snapshot","create","fast",volume,"intervening")
    t.answer("y")
    t.read(b"removal inventory changed after approval")
    assert t.proc.wait(timeout=30) != 0
    os.close(t.fd)
    assert incus("config","get",service,"volatile.uuid")==before
    assert "intervening" in incus("storage","volume","info","fast",volume)
    plan = json.loads(run("backup-guests","run","--plan"))
    marker = plan["blocked_lifecycle"]
    assert not plan["pending_captures"] and marker["command"][-3:]==["remove","prod",service]
    assert not marker.get("resource_changes")
    run("backup-guests","resolve-lifecycle",marker["id"])
    run("backup-guests","verify",service,"--compare")
    print("Intervening snapshot blocked removal. Guest and capture preserved.")


def bbr():
    import socket
    gateway = Path(shutil.which("backup")).read_text()
    helper = Path(re.search(r"^exec (/nix/store/[^ ]+/bin/backup-gateway) ", gateway, re.M)[1]).with_name("backup-bbr")
    env = dict(os.environ, INCUS_BACKUP_BBR_HOST="127.0.0.1")
    run("modprobe", "tcp_bbr")
    left, right = socket.socketpair()
    with left, right:
        left.settimeout(8)
        with subprocess.Popen([helper, "127.0.0.1", "23"], env=env, stdout=right) as proc:
            right.close()
            _, fds, _, _ = socket.recv_fds(left, 1, 1)
            assert proc.wait(timeout=10) == 0 and len(fds) == 1
            with socket.socket(fileno=fds[0]) as tcp:
                tcp.settimeout(8)
                assert tcp.getsockopt(socket.IPPROTO_TCP, socket.TCP_CONGESTION, 32).rstrip(bytes(1)) == b"bbr"
                assert tcp.recv(100).startswith(b"SSH-2.0")
    for host, port in [("127.0.0.1", "22"), ("127.0.0.2", "23")]:
        result = subprocess.run([helper, host, port], env=env, capture_output=True)
        assert result.returncode and b"Unexpected backup SSH destination" in result.stderr
    print("BBR socket handoff, SSH banner and destination checks passed")


if __name__!="__main__":
    pass
elif sys.argv[1:]==["bbr"]:
    bbr()
elif sys.argv[1:]==["cancel"]:
    cancellation()
elif sys.argv[1:]==["drift"]:
    drift()
elif sys.argv[1:]==["deploy"]:
    deploy()
elif sys.argv[1:]==["compact"]:
    cutover = runpy.run_path(str(Path(__file__).with_name("hostlab-cutover.py")))
    cutover["compact"](sudo)
elif sys.argv[1:]==["setup"]:
    setup()
else:
    action,typ=sys.argv[1:]
    assert typ in ("container","virtual-machine") or (action=="revoked" and typ=="sibling")
    service="hostlab-restore-"+typ
    if action in ("audit","revoked"):
        audit(service,action)
    else:
        {"enroll":enroll,"restore":restore,"jobs":jobs,"rotate":rotate}[action](service)
