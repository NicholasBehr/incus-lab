"""Fresh-disk acceptance fixture. Only inside the two isolated nested labs."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import time

fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
run, incus, admin, root, auth, registry, workstation = (
    fixture[k] for k in ("run", "incus", "admin", "root", "auth", "registry", "workstation"))
offsite = Path("/offsite")
storage = Path("/home/borg")
prefix = "hostlab-restore-"
roles = ("container", "sibling", "virtual-machine")
settings = Path("/etc/backup-guests-instances.json")


def locked(*args):
    run("backup-guests", "with-lock", "--", "incus", "--project", "prod", *args)


def guest(name, *args):
    return incus("exec", name, "--", *args)


def ready(name):
    for _ in range(100):
        try:
            if guest(name, "cat", "/persist/marker") == "primary":
                return
        except subprocess.CalledProcessError:
            pass
        time.sleep(1)
    raise RuntimeError("guest not ready")


def volume_test(name, seed):
    ready(name)
    if seed:
        guest(name, "sh", "-ec", "echo disposable >/root/excluded-root")
        if name.endswith("virtual-machine"):
            assert guest(name, "findmnt", "-n", "-o", "FSTYPE", "--mountpoint", "/persist") == "virtiofs"
    else:
        guest(name, "test", "!", "-e", "/root/excluded-root")
    for mount in ("persist", "persist-data"):
        path = "/" + mount + "/identity"
        value = hashlib.sha256((name + "/" + mount).encode()).hexdigest()
        if seed:
            guest(name, "sh", "-ec", 'echo "$1" > "$2"; chown 1234:1234 "$2"', "sh", value, path)
            # Linux x86_64 setxattr. Named user 1235 gets read access only.
            guest(name, "perl", "-e", """
$p=shift; $k="system.posix_acl_access";
$v=pack("L",2).join("",map {pack("SSL",@$_)}
 ([1,6,-1],[2,4,1235],[4,0,-1],[16,4,-1],[32,0,-1]));
syscall(188,$p,$k,$v,length($v),0)==0 or die $!;
""", path)
        assert guest(name, "stat", "-c", "%u:%g:%a", path) == "1234:1234:640"
        assert guest(name, "setpriv", "--reuid", "1235", "--regid", "1235",
                     "--clear-groups", "cat", path) == value
        guest(name, "setpriv", "--reuid", "1236", "--regid", "1236", "--clear-groups",
              "test", "!", "-r", path)
        print(name, mount, value, "ownership and ACL OK", flush=True)


def records():
    result = {}
    for file in (admin/"vault").iterdir():
        item = json.loads(file.read_bytes())
        data = json.loads(item["fields"][0]["value"])
        result[data["service_id"]] = file, data
    return result


def local(data, *args):
    # Open only the stand-in provider's encrypted repository in a fresh client.
    with tempfile.TemporaryDirectory() as temp:
        env = dict(PATH=os.environ["PATH"], HOME=temp, BORG_BASE_DIR=temp,
                   BORG_PASSPHRASE=data["password"])
        repo = storage / (data["service"] + "-" + data["service_id"][:12])
        return subprocess.check_output(["borg", *(a.replace("@repo", str(repo)) for a in args)], env=env)


def capture(name, external=False):
    run("backup-guests", "run", name, "--yes")
    binding, = [b for p in registry.glob("*.json") if (b := json.loads(p.read_bytes()))["name"] == name and not b["retired"]]
    sid = binding["id"]
    data = records()[sid][1]
    listing = json.loads(local(data, "list", "--json", "@repo"))
    assert listing["repository"]["id"] == binding["repo"]
    point = max(r["name"] for r in listing["archives"] if r["name"].startswith("backup-guests-lab--"))
    manifest = json.loads(local(data, "extract", "--stdout", "@repo::"+point, "manifest.json"))
    assert manifest["binding"]["service_id"] == sid
    paths = local(data, "list", "--short", "@repo::"+point).decode().splitlines()
    assert not any("excluded-root" in p or "excluded-external" in p for p in paths)
    assert all("volumes/"+m+"/identity" in paths for m in ("persist", "persist-data"))
    if external:
        assert "/data" in json.dumps(manifest["recovery_metadata"]["external_dependencies"])
    print("Verified capture", sid, point, "external", external, flush=True)


def seed(role):
    name = prefix + role
    volume_test(name, True)
    if role == "sibling":
        locked("storage", "volume", "create", "fast", "lab-external", "size=128MiB")
        locked("config", "device", "add", name, "external", "disk", "pool=fast",
               "source=lab-external", "path=/data")
        guest(name, "sh", "-ec", "mountpoint /data && echo external >/data/excluded-external")
        capture(name, True)
        locked("config", "device", "remove", name, "external")
    capture(name)
    ready(name)
    locked("stop", name, "--timeout", "120")


def export():
    assert not any(offsite.iterdir()) and not (registry.parent/"journals/.lifecycle").exists()
    rows = [json.loads(p.read_bytes()) for p in registry.glob("*.json")]
    assert len(rows) == len(records()) == 4 and sum(r["retired"] for r in rows) == 1
    assert all(i["status"] == "Stopped" for i in json.loads(incus("list", "--format=json")))
    entries = auth.read_text().splitlines()
    keys = []
    for row in rows:
        directory = Path("/var/lib/incus-backup-credentials") / row["id"]
        blob = (directory/"ssh-key.pub").read_text().split()[1]
        assert sum(blob in line for line in entries) == int(not row["retired"])
        keys.append((directory, blob))
    kept = [line for line in entries if all(blob not in line for _,blob in keys)]
    assert len(kept)==1 and kept[0]==json.loads((admin/"profile").read_bytes())["storageKey"]
    auth.write_text(kept[0]+"\n")
    for directory, blob in keys:
        for port in (22,23):
            pin = directory/"known-hosts"
            if port == 22:
                pin = directory/"loss-port22"
                pin.write_text("127.0.0.1 "+json.loads((admin/"profile").read_bytes())["trust"]["pin22"]+"\n")
            result = subprocess.run(["ssh","-F","/dev/null","-i",directory/"ssh-key",
                            "-oIdentitiesOnly=yes","-oIdentityAgent=none","-oBatchMode=yes",
                            "-oUserKnownHostsFile="+str(pin),"-oStrictHostKeyChecking=yes",
                            "-p",str(port),"box@127.0.0.1","pwd"], capture_output=True)
            assert result.returncode==255 and b"Permission denied (" in result.stderr
        print("Denied on both ports", directory.name, hashlib.sha256(blob.encode()).hexdigest())
    run("tar", "-cf", offsite/"provider.tar", "-C", "/home", "borg", "-C", root, "server23")
    run("tar", "-cf", offsite/"vault.tar", "-C", admin, "storage", "signer", "vault")
    run("git", "-c", "safe.directory="+str(root/"checkout"), "-C", root/"checkout",
        "bundle", "create", offsite/"sources.bundle", "--all")
    os.sync()
    print("Exported only synthetic provider, vault and pinned Git bundle")
    print("Provider pin", json.loads((admin/"profile").read_bytes())["trust"]["pin23"])


def rebuild():
    assert set(p.name for p in offsite.iterdir()) == {"provider.tar","vault.tar","sources.bundle"}
    assert not any(p.exists() for p in (root, storage, registry.parent, Path("/var/lib/incus-backup-credentials"),
                                         Path("/var/cache/incus-backup")))
    assert not json.loads(incus("image","list","--format=json"))
    fixture["setup"](offsite)
    assert not (admin/".local").exists()
    assert len(auth.read_text().splitlines()) == 1
    print("Replacement provider pin",json.loads((admin/"profile").read_bytes())["trust"]["pin23"])
    print("Revision",run("runuser","-u","nobody","--","git","-C",root/"checkout","rev-parse","HEAD"))
    print("Services",[(sid,row["service"],row["repository"]) for sid,(_,row) in records().items()])

def reject(command, message):
    client = workstation(*command)
    try:
        client.finish(120)
    except RuntimeError:
        assert client.proc.returncode != 0 and message in client.buffer, client.buffer[-240:]
        return
    raise AssertionError("unsafe recovery accepted")


def candidate(data):
    result = json.loads(local(data, "list", "--json", "@repo"))
    assert result["repository"]["id"] == data["repository"]
    points = {r["name"]:r["id"] for r in result["archives"]}
    point = max(k for k in points if k.startswith("backup-guests-lab--prod--"))
    manifest = json.loads(local(data, "extract", "--stdout", "@repo::"+point, "manifest.json"))
    image = manifest["recovery_metadata"]["image_archive"]
    print("Pair", data["service_id"], point, points[point], image, points[image], flush=True)
    return point, image


def faults(sid):
    file, data = records()[sid]
    assert not registry.exists() and not json.loads(incus("list","--format=json"))
    assert sum(d["service"]==data["service"] for _,d in records().values()) == 2
    reject(["recover-host","--plan","profile",data["service"]], b"invalid enrollment field")
    point, image = candidate(data)
    command = ["recover-host","profile",sid,point]
    original = file.read_bytes()
    try:
        for change, message in ((dict(repository="a"*64),b"mismatched escrow"),
                                (dict(password="b"*64),b"borg list operation failed")):
            item = json.loads(original)
            item["fields"][0]["value"] = json.dumps(dict(data, **change))
            file.write_text(json.dumps(item))
            reject(command, message)
    finally:
        file.write_bytes(original)
    repo = storage/(data["service"]+"-"+sid[:12])
    with tempfile.TemporaryDirectory(dir=storage.parent) as tmp:
        hold = Path(tmp)/"original"
        repo.rename(hold)
        try:
            shutil.copytree(hold,repo)
            local(data, "delete", "@repo::"+image)
            run("chown","-R","box",repo)
            reject(command,b"unpaired or mismatched recovery point")
        finally:
            if repo.exists():
                repo.rename(Path(tmp)/"damaged-copy")
            hold.rename(repo)
    assert not registry.exists() and len(auth.read_text().splitlines())==1
    print("Name, mismatched escrow, incorrect password and missing image all rejected",flush=True)


def recover_one(sid, isolate=False):
    data = records()[sid][1]
    name = data["service"]
    assert name in {prefix+r for r in roles}
    typ = "virtual-machine" if name.endswith("virtual-machine") else "container"
    started = time.monotonic()
    point, image = candidate(data)
    isolated = None
    if isolate:
        isolated, = [storage/(r["service"]+"-"+i[:12]) for i,(_,r) in records().items()
                     if r["service"]==prefix+"sibling"]
        isolated.chmod(0)
    try:
        if isolate:
            reject(["recover-host","--plan","profile"],b"partial catalog")
            fixture["restore"](typ,name,sid,interrupt=True)
            pending = registry/(".recover-"+sid)
            generation = pending.read_text().split()[-1]
            assert len(auth.read_text().splitlines())==2
        fixture["restore"](typ,name,sid)
        row = json.loads((registry/(sid+".json")).read_bytes())
        assert row["repo"]==data["repository"] and row["attested"] and not row["retired"]
        assert not row["uuid"].startswith(("pending:","recovery:"))
        if isolate:
            assert row["generation"]==generation and len(auth.read_text().splitlines())==2
        assert incus("config","get",name,"volatile.base_image")==image.split("-")[-1]
        volume_test(name, False)
        base = Path("/var/lib/incus-backup-credentials")/sid/row["generation"]
        blob = (base/"ssh-key.pub").read_text().split()[1]
        assert auth.read_text().count(blob)==1
        print("Fresh writer",sid,hashlib.sha256(blob.encode()).hexdigest(),flush=True)
        print("Recovered",name,point,round(time.monotonic()-started,1),"seconds",flush=True)
    finally:
        if isolated:
            isolated.chmod(0o700)

def schedule():
    assert len(list(registry.glob("*.json"))) == 3
    assert len(auth.read_text().splitlines()) == 4
    for role in roles:
        ready(prefix+role)
    hidden = Path("/root/disconnected-workstation")
    assert not hidden.exists()
    admin.rename(hidden)
    try:
        assert not admin.exists()
        fixture["offline"](3)
        for role in roles:
            name = prefix + role
            ready(name)
            row, = json.loads(run("backup-guests","history",name,"--latest","--json"))
            print("Scheduled", name, row["archive"], flush=True)
    finally:
        hidden.rename(admin)
    assert not (registry.parent/"journals/.lifecycle").exists()
    run("tar","-cf",offsite/"after.tar","-C","/home","borg")
    os.sync()

if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions must be enabled")
    os.umask(0o077)
    assert os.geteuid() == 0 and Path("/etc/incus-backup-synthetic-host-lab").exists()
    assert run("hostname", "-s") == "backup-guests-lab"
    assert run("findmnt", "-no", "SOURCE", "--mountpoint", offsite) == "incus_offsite"
    if sys.argv[1:] == ["create-sibling"]:
        fixture["create"]("container", prefix+"sibling")
    elif len(sys.argv)==3 and sys.argv[1]=="seed" and sys.argv[2] in roles:
        seed(sys.argv[2])
    elif len(sys.argv)==3 and sys.argv[1]=="faults":
        faults(sys.argv[2])
    elif len(sys.argv) in (3,4) and sys.argv[1]=="restore" and sys.argv[3:] in ([], ["--isolate"]):
        recover_one(sys.argv[2], "--isolate" in sys.argv)
    elif sys.argv[1:] == ["schedule"]:
        schedule()
    elif sys.argv[1:] == ["export"]:
        export()
    elif sys.argv[1:] == ["rebuild"]:
        rebuild()
    else:
        raise SystemExit("invalid host-loss stage")
