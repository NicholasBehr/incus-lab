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
SetEnv PATH=/run/current-system/sw/bin:/run/wrappers/bin
AllowUsers admin
""")
    run(shutil.which("sshd"),"-f",conf,"-E",root/"login-log")
    fixture["script"](admin/"tailscale",'''#!/bin/sh
set -eu
if test "$*" = 'status --json'; then
  echo '{"BackendState":"Running","Peer":{"kafka":{"Online":true,"Tags":["tag:kafka"],"TailscaleIPs":["10.78.0.2"]}}}'
  exit
fi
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


def check_inventory(service, points):
    structured = client("inventory",service,"--json")
    structured.finish()
    report, = [json.loads(line) for line in structured.buffer.splitlines() if line.startswith(b"{")]
    assert report["schema_version"] == 1 and report["ok"] and not report["missing_escrow"]
    row, = report["services"]
    assert row["service"] == service and row["points"] == points and not row["audit_required"]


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
    assert "password for admin:" not in t.read(b"First recovery pair")
    t.read(b"Exclusion released.")
    t.read(b"Verified backup-evidence-")
    t.finish()
    inv = client("inventory",service)
    inv.finish()
    assert b"metadata checked" in inv.buffer and b"nothing to reclaim" in inv.buffer
    check_inventory(service, 1)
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
    assert "DONE" in run("backup","jobs")
    snapshots = [json.loads(line) for line in run("backup","follow",job[:8],"--json").splitlines()]
    assert all(item["schema"] == 1 and item["job"]["id"] == job for item in snapshots)
    finished = snapshots[-1]["job"]
    assert finished["state"] == "completed"
    row = finished["services"][service]
    assert row["image_cached"] and row["archive"] and row["remote_reused"] > 0, row
    assert row["uploaded"] > 0 and row["downloaded"] > 0 and row["processed"] > 0, row
    assert {"shutdown","snapshot","restart"} <= row["timings_ms"].keys()
    assert row["active"] is None
    assert finished in json.loads(run("backup","jobs","--json"))["jobs"]
    assert json.loads(Path("/var/lib/incus-backup/job-history",job).read_text()) == finished
    view = Terminal("env","TERM=xterm","backup","follow",job[:8])
    view.finish()
    assert b"Completed" in view.buffer and b"image cached" in view.buffer, view.buffer
    report = run("backup","follow",job)
    assert "Finished 1/1" in report and "Completed" in report and "image cached" in report
    log = run("backup","follow",job,"--log")
    assert "incremental candidate" in log, log[-500:]
    reused = re.search(r"Volume verification read [0-9,]+ bytes, reused ([0-9,]+)",log)
    assert reused and int(reused[1].replace(",","")) > 0,log[-900:]
    assert "full verification" in run("backup","run",service,"--full","--plan")
    assert "completed" in run("backup","jobs")
    assert "checking retained root image metadata" in log and "verifying planned root image" not in log
    assert job in run("backup","history",service,"--details")
    full = Terminal("backup","run",service,"--full","--detach")
    yes(full)
    full.finish()
    ident = re.search(rb"Job ([a-f0-9]{16})",full.buffer)[1].decode()
    result = json.loads(run("backup","follow",ident,"--json").splitlines()[-1])["job"]
    forced = result["services"][service]
    assert not forced["image_cached"] and forced["downloaded"] > row["downloaded"]
    assert "verifying planned root image" in run("backup","follow",ident,"--log")
    print(service, "received bytes, incremental", row["downloaded"], "full", forced["downloaded"], flush=True)
    t = client("verify",service,"--compare")
    sudo(t)
    t.finish(300)
    assert "completed" in run("backup","jobs")
    print("Detached capture, local follow and remote comparison passed",service)


def evidence(service):
    # A full repository check can suggest a date. A capture alone cannot.
    run("backup-guests", "verify", service)
    marker = Path("/var/lib/incus-backup/journals/.lifecycle")
    def review():
        t = client("audit",service)
        sudo(t)
        for tag in (b"Add holds", b"Approve removals"):
            t.read(tag)
            t.answer("")
        t.read(b"'host' confirms matching host check")
        t.answer("host")
        for tag in (b"Restore drill",b"Free storage",b"Required reserve"):
            t.read(tag)
            t.answer("")
        review_text = t.read(b"Sign the audit")
        assert "Review before signing" in review_text and "Repository check" in review_text
        assert "Removal approvals" in review_text and '"free_bytes"' not in review_text
        assert not marker.exists()
        return t

    t = review()
    t.answer("n")
    assert t.proc.wait(timeout=30) != 0 and not marker.exists()
    os.close(t.fd)
    lost = admin/"lose-document-reply"
    lost.touch()
    try:
        t = review()
        t.answer("y")
        t.read(b"Exclusion released.")
        t.read(b"Retry with backup evidence export ")
        sid=t.read(b" --vault").strip()
        assert re.fullmatch("[a-f0-9]{32}",sid)
        assert t.proc.wait(timeout=30) != 0 and not marker.exists()
        os.close(t.fd)
    finally:
        lost.unlink()
    documents = set((admin/"documents").iterdir())
    export = client("evidence","export",sid,"--vault")
    export.read(b"Keep this digest independently ")
    digest = export.read(b"\n").strip()
    export.finish()
    assert len(digest)==64 and set((admin/"documents").iterdir())==documents
    state=admin/".local/state/backup-admin/backup-guests-lab"/sid
    saved=state.with_name(".vault-"+sid)
    state.rename(saved)
    restore=client("evidence","import",sid,"--vault")
    restore.read(b"digest > ")
    restore.answer(digest)
    restore.finish()
    for record in saved.glob("audit-*.json"):
        assert record.read_bytes()==(state/record.name).read_bytes()
    print("Pre-lock cancellation, matching scrub, uncertain write, retry and empty-state vault import passed")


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
    if action=="audit":
        yes(t,b"carry forward the audit chain?")
    for marker in (b"Add holds",b"Approve removals",b"Full data check",b"Restore drill",b"Free storage",b"Required reserve"):
        t.read(marker)
        if action=="audit":
            assert not Path("/var/lib/incus-backup/journals/.lifecycle").exists()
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


def deploy(service="hostlab-restore-sibling"):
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
        sudo(t)
        t.read(b"Verified backup-evidence-")
        t.read(b"Open credential setup")
        t.answer("n")
    fixture["finish_create"](service,t,defer)
    run("backup-guests","doctor",service)
    print("New deployment received an independent repository")


def benchmark():
    """Compare equal-size fresh writes on four independent loopback SSH repositories."""
    deploy("hostlab-restore-parallel")
    measure_workers()


def measure_workers():
    ready = runpy.run_path(str(Path(__file__).with_name("hostlab-cutover.py")))["ready"]
    services = ["hostlab-restore-"+suffix for suffix in ("container","virtual-machine","sibling","parallel")]
    config = Path("/etc/backup-guests-instances.json")
    original = config.read_bytes()
    try:
        # Keep the repository contents fixed across the two full-check runs.
        for action, count in (("run",2),("run",4),("verify",2),("verify",4)):
            config.write_text(json.dumps(dict(json.loads(original), workers=count, verificationWorkers=count)))
            if action=="run":
                for name in services:
                    if name.endswith("-virtual-machine"):
                        ready(name)
                    incus("exec",name,"--","dd","if=/dev/urandom","of=/persist-data/benchmark","bs=1M","count=16","status=none")
            t = Terminal("backup",action,"--detach")
            if action=="run":
                yes(t)
            t.finish()
            job = re.search(rb"Job ([a-f0-9]{16})",t.buffer)[1].decode()
            # A disconnected display cannot own the worker.
            view = Terminal("env","TERM=xterm","backup","follow",job[:8])
            view.read(b"Ctrl+C detaches")
            view.proc.terminate()
            view.proc.wait(timeout=5)
            os.close(view.fd)
            snapshots = [json.loads(line)["job"] for line in run("backup","follow",job,"--json").splitlines()]
            last = snapshots[-1]
            rows = last["services"]
            assert set(rows)==set(services) and last["state"]=="completed"
            assert all(row["phase"]=="Completed" for row in rows.values())
            peak=max(sum(row["active"] is not None for row in snap["services"].values()) for snap in snapshots)
            assert peak<=count
            print(action, count, "workers", (last["finished_ms"]-last["started_ms"])/1000, "s",
                  sum(row["uploaded"] for row in rows.values()), "sent",
                  sum(row["downloaded"] for row in rows.values()), "received",peak,"peak sampled streams",flush=True)
    finally:
        config.write_bytes(original)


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
elif sys.argv[1:]==["benchmark"]:
    benchmark()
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
        {"evidence":evidence,"enroll":enroll,"restore":restore,"jobs":jobs,"rotate":rotate}[action](service)
