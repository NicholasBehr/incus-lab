"""Run only in the fresh loopback hostlab-bootstrap fixture."""
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import subprocess
import sys
import time

f = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
run, incus, Terminal = f["run"], f["incus"], f["Terminal"]
root, admin = f["root"], f["admin"]
cfg = Path("/etc/backup-guests-instances.json")
if (not __debug__ or os.geteuid() or not Path("/etc/incus-backup-synthetic-host-lab").exists()
        or run("hostname", "-s") != "backup-guests-lab"
        or json.loads(cfg.read_bytes())["enrollment"]["trust"]["storage"] != "box@127.0.0.1"):
    raise SystemExit("disposable signed loopback fixture required")
os.umask(0o077)
services = ["hostlab-restore-container", "hostlab-restore-virtual-machine"]
name = services[0]


def ready(service):
    for _ in range(120):
        probe = subprocess.run(["incus", "--project", "prod", "exec", service, "--",
                                "systemctl", "is-active", "systemd-logind"], capture_output=True)
        if probe.returncode == 0 or (service == name and probe.stdout.strip() == b"inactive"):
            return
        time.sleep(1)
    raise RuntimeError("guest not ready")


def provision(service):
    kind = service.removeprefix("hostlab-restore-")
    image = f["build_image"](kind, "one")
    rev = run("runuser", "-u", "nobody", "--", "git", "-C", root/"checkout", "rev-parse", "HEAD")
    def locked(*args):
        run("backup-guests", "with-lock", "--", "incus", "--project", "prod", *args)
    locked("init", image, service, "-c", "user.service.kind="+kind, "-c", "user.service.project=prod",
           "-c", "user.service.revision="+rev, "-c", "security.guestapi=true",
           *(["-c", "security.privileged=false"] if kind=="container" else []), "-d", "root,size=4GiB", "-c", "limits.memory=768MiB", "-c", "limits.cpu=1")
    for device, pool in (("persist", "fast"), ("persist-data", "bulk")):
        volume = service+"-"+device
        locked("storage","volume","create",pool,volume,"size=256MiB")
        locked("config","device","add",service,device,"disk","pool="+pool,"source="+volume,"path=/"+device,
               *(["io.bus=virtiofs"] if kind=="virtual-machine" else []))
    locked("start",service)
    ready(service)
    incus("exec",service,"--","sh","-ec",f"""
echo old >/persist/marker
echo kept >/persist-data/marker
echo prod:{service}:persist:{service}-persist >/persist/.incus-service-volume
echo prod:{service}:persist-data:{service}-persist-data >/persist-data/.incus-service-volume
""")
    (root/(service+".uuid")).write_text(incus("config","get",service,"volatile.uuid"))


def legacy(rollback=False):
    old = root/"shared"
    password = root/"legacy-password"
    env = dict(os.environ, BORG_REPO=str(old), BORG_PASSCOMMAND="cat "+str(password),
               BORG_BASE_DIR=str(root/"shared-cache"))
    def execute(*args):
        return subprocess.check_output(args, text=True, env=env)
    if not rollback:
        assert not old.exists()
        password.write_text(secrets.token_hex(32))
        execute("borg","init","--append-only","-e","repokey-blake2",str(old))
    saved = root/"paused"
    assert not saved.exists()
    cfg.rename(saved)
    try:
        for service in services:
            ready(service)
        before = json.loads(execute("borg","list","--json",str(old)))["archives"]
        execute("backup-guests","run","--yes")
        after = json.loads(execute("borg","list","--json",str(old)))["archives"]
        assert {a["id"] for a in before} <= {a["id"] for a in after}
        for service in services:
            point = [a["name"] for a in after if "--prod--"+service+"--" in a["name"]][-1]
            assert execute("borg","extract","--stdout",str(old)+"::"+point,"volumes/persist-data/marker") == "kept\n"
        print(execute("backup-guests","migration","baseline"),flush=True)
    finally:
        saved.rename(cfg)


def onboard(service):
    ready(service)
    wizard = Terminal("backup-guests","onboard",service)
    wizard.read(b"[y/N] > ")
    wizard.answer("y")
    wizard.read(b"trusted workstation.")
    client=f["workstation"]("enroll", "profile", service)
    message=client.read(b"[y/N] > ")
    f["authorize"](message)
    client.answer("y")
    client.finish()
    wizard.read(b"[y/N]")
    wizard.answer("y")
    wizard.finish(600)
    ready(service)
    assert incus("config","get",service,"volatile.uuid") == (root/(service+".uuid")).read_text()
    assert incus("exec",service,"--","cat","/persist/marker") == "old"
    assert incus("exec",service,"--","cat","/persist-data/marker") == "kept"
    print("Enrolled existing",service,flush=True)


def dispatch():
    for service in services:
        ready(service)
    start=(int(time.time())//60+1)*60
    saved=cfg.read_bytes()
    config=json.loads(saved)
    config["windows"]["night"]=time.strftime("%H:%M",time.localtime(start))
    try:
        cfg.write_text(json.dumps(config))
        time.sleep(max(0,start+1-time.time()))
        run("backup-guests","dispatch","night")
        job = json.loads(run("backup","jobs","--json"))["jobs"][0]
        assert job["command"]=="dispatch night" and job["state"]=="completed", job
        assert all(job["services"][name]["archive"] for name in services)
        print(run("backup-guests","migration","check","1800"),flush=True)
        assert subprocess.run(["backup-guests","migration","check","0"],capture_output=True).returncode
    finally:
        cfg.write_bytes(saved)


def service_id():
    return json.loads(run("backup-guests","status",name,"--json"))["services"][0]["service_id"]


def rotate():
    sid=service_id()
    host=Terminal("backup-guests","rotate-writer",name)
    first=host.read(b"[y/N] > ")
    old,=[line.strip() for line in first.splitlines() if line.startswith("restrict,")]
    host.answer("y")
    update=host.read(b"[y/N] > ")
    auth=f["auth"]
    lines=auth.read_text().splitlines()
    assert lines.count(old)==1
    f["authorize"](update)
    auth.write_text("\n".join(x for x in auth.read_text().splitlines() if x!=old)+"\n")
    host.answer("y")
    host.read(b"trusted workstation.")
    client=f["workstation"]("rotate-writer","profile",sid)
    client.read(b"[y/N] > ")
    client.answer("y")
    client.read(b"code shown on the host > ")
    host.read(b"Recovery code ")
    client.answer(host.read(b"\n").strip())
    client.finish()
    host.finish()
    run("backup-guests","doctor",name)
    print("Old writer denied. Replacement passed repository and recovery pair checks.",flush=True)


def audit(hold=(), remove=(), changed=False):
    sid=service_id()
    path=admin/"review.json"
    now=int(time.time())
    path.write_text(json.dumps(dict(hold=list(hold),remove=list(remove),free_bytes=200,
                                    reserve_bytes=100,full_check=now,drill=now)))
    run("chown","admin",path)
    host=Terminal("backup-guests","maintenance","audit",sid)
    host.read(b"trusted workstation.")
    client=f["workstation"]("audit","profile",sid,"review.json")
    client.read(b"code displayed on the host > ")
    host.read(b"Verify maintenance code ")
    client.answer(host.read(b"\n").strip())
    if changed:
        client.read(b"carry forward the audit chain? [y/N] > ")
        client.answer("y")
    if remove:
        client.read(b"Release these recovery holds? [y/N] > ")
        client.answer("y")
    client.read(b"[y/N] > ",300)
    client.answer("y")
    client.finish()
    host.finish()
    print("Signed review acknowledged",flush=True)


def retention():
    for _ in range(2):
        run("backup-guests","run",name,"--yes")
    output=run("backup-guests","prune",name,"--plan")
    ids=re.findall(r"^  Remove archive  ([a-f0-9]{64})$",output,re.M)
    assert f"Proposed archive removals   {len(ids)}" in output
    assert ids
    audit(hold=ids)
    prune=["backup-guests","prune",name,"--yes"]
    denied=subprocess.run(prune,capture_output=True)
    assert denied.returncode and b"unapproved removals" in denied.stderr,denied.stderr[-500:]
    print("Held removals refused",flush=True)
    audit(remove=ids)
    run(*prune)
    audit()
    sid=service_id()
    state=admin/".local/state/backup-admin/backup-guests-lab"/sid
    export=Terminal("runuser","-u","admin","--",f["shutil"].which("backup-admin"),
                    "evidence","export",str(admin/"profile"),sid,str(admin/"independent"))
    export.read(b"Keep this digest independently ")
    digest=export.read(b"\n").strip()
    export.finish()
    assert len(digest)==64
    away=state.with_name(".saved-"+sid)
    state.rename(away)
    restore=Terminal("runuser","-u","admin","--",f["shutil"].which("backup-admin"),
                     "evidence","import",str(admin/"profile"),sid,str(admin/"independent"))
    restore.read(b"digest > ")
    restore.answer(digest)
    restore.finish()
    assert all((state/p.name).read_bytes()==p.read_bytes() for p in (admin/"independent").iterdir())
    print("Signed evidence exported, verified and restored from an empty directory",flush=True)


def dated_fixture(sid):
    """Append synthetic evidence with an old loss time in the isolated lab only."""
    assert re.fullmatch("[a-f0-9]{32}", sid)
    fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-signing.py")))
    encode, signed, verify = (fixture[k] for k in ("encode", "signed", "verify"))
    state = admin/".local/state/backup-admin/backup-guests-lab"/sid
    trust = json.loads(cfg.read_bytes())["enrollment"]["trust"]
    assert trust["storage"] == "box@127.0.0.1" and trust["host"] == "backup-guests-lab"
    signer = admin/"signer"
    record = json.loads((f["registry"]/(sid+".json")).read_bytes())
    assert record["id"] == sid and record["name"] == name
    keys = Path("/var/lib/incus-backup-credentials")/sid
    if record.get("generation"):
        assert re.fullmatch("[a-f0-9]{32}", record["generation"])
        keys /= record["generation"]
    release = keys/"last-maintenance.json"
    previous = json.loads(sorted(state.glob("audit-*.json"))[-1].read_bytes())
    head = hashlib.sha256(encode(previous)).hexdigest()
    row = verify(previous, "inventory-v1", trust["signer"])
    response = verify(json.loads(release.read_bytes()), "maintenance-release", trust["signer"])
    assert response["evidence"] == head and response["challenge"]["service"] == sid
    assert row["service"] == sid and 0 <= int(time.time())-row["last_loss"] < 30*86400
    row.update(parent=head, sequence=row["sequence"]+1, last_loss=int(time.time())-30*86400)
    aged = signed("inventory-v1", row, signer)
    new = state/f"audit-{row['sequence']:08}.json"
    with new.open("xb") as file:
        file.write(encode(aged))
    run("chown", "admin", new)
    response["evidence"] = hashlib.sha256(encode(aged)).hexdigest()
    response["challenge"].update(previous=head, nonce=secrets.token_hex(32))
    f["shutil"].copyfile(release, root/("original-release-"+secrets.token_hex(6)))
    replacement = release.with_name("dated-"+secrets.token_hex(6))
    with replacement.open("xb") as file:
        file.write(encode(signed("maintenance-release", response, signer)))
    replacement.replace(release)


def compact(console_sudo=None):
    sid = service_id()
    binary = Path(f["shutil"].which("backup-admin"))
    console = binary.resolve().with_name("backup")

    def export():
        folder = admin/("evidence-" + secrets.token_hex(6))
        job = Terminal("runuser", "-u", "admin", "--", binary, "evidence", "export",
                       admin/"profile", sid, folder)
        job.finish()
        return folder

    # Check eligibility with the real console before a durable host exclusion.
    early = Terminal("runuser", "-u", "admin", "--", admin/"start", console,
                     "compact", sid, export())
    early.read(b"30-day grace", 300)
    assert early.proc.wait(timeout=30) != 0
    os.close(early.fd)
    assert not Path("/var/lib/incus-backup/journals/.lifecycle").exists()
    dated_fixture(sid)
    folder = export()
    repo = Path("/home/borg") / (name + "-" + sid[:12])
    f["shutil"].copytree(repo, root / ("rollback-" + secrets.token_hex(6)))
    if console_sudo:
        client = Terminal("runuser", "-u", "admin", "--", admin/"start", console, "compact", sid, folder)
        console_sudo(client)
    else:
        host = Terminal("backup-guests", "maintenance", "compact", sid)
        host.read(b"trusted workstation.")
        client = Terminal("runuser", "-u", "admin", "--", admin/"start", binary, "compact", "profile", sid, folder)
        client.read(b"code displayed on the host > ")
        host.read(b"Verify maintenance code ")
        client.answer(host.read(b"\n").strip())
    client.read(b"[y/N] > ", 300)
    client.answer("y")
    client.read(b"3/3  Verifying surviving data", 300)
    client.finish(600)
    if not console_sudo:
        host.finish()
    run("backup-guests", "doctor", name)
    print("Early reclaim refused. Simulated grace, compact, readback and signed release passed.")


if __name__=="__main__":
    stage,=sys.argv[1:]
    if stage=="prepare":
        for service in services:
            provision(service)
    elif stage=="shared":
        legacy()
    elif stage=="rollback":
        legacy(True)
    elif stage in services:
        onboard(stage)
    elif stage=="dispatch":
        dispatch()
    elif stage=="retention":
        retention()
    elif stage=="audit":
        audit(changed=True)
    elif stage=="compact":
        compact()
    elif stage=="rotate":
        rotate()
    else:
        raise SystemExit("unknown drill stage")
