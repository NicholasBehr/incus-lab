"""Disposable nested NixOS lab with local synthetic storage.

Run setup once, then exercise each service. The test fixture substitutes the
vault and tailnet relay. The administrative agent and SSH server are real.
"""
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import subprocess
import sys
import time

root = Path("/var/tmp/bootstrap-lab")
admin = root / "admin"
auth = Path("/home/.ssh/authorized_keys")
registry = Path("/var/lib/incus-backup/instances")
deploy = "deploy-guest"
backup = "backup-guests"


def run(*args, data=None):
    return subprocess.run(args, input=data, check=True, stdout=subprocess.PIPE, text=True).stdout.strip()


def incus(*args, data=None):
    return run("incus", "--project", "prod", *args, data=data)


def script(path, content):
    path.write_text(content)
    path.chmod(0o755)


def key(path):
    run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", path)
    return " ".join(Path(str(path) + ".pub").read_text().split()[:2])


def setup(recovery=None):
    assert not json.loads(incus("list", "--format=json"))
    assert not any(p.exists() for p in [auth, registry, root, Path("/home/borg"),
                                         Path("/etc/deploy-guest.json"), Path("/etc/backup-guests-instances.json")])
    root.mkdir()
    root.chmod(0o755)
    admin.mkdir()
    run("useradd", "-M", "-d", admin, "-s", "/bin/sh", "admin")
    run("groupadd","-r","backup-session-list")
    run("usermod","-a","-G","backup-session-list","admin")
    script(root/"shell", '#!/bin/sh\ncd /home || exit 1\nexport PATH=/var/tmp/bootstrap-lab:/run/current-system/sw/bin\nexec /bin/sh "$@"\n')
    run("useradd", "-M", "-d", "/var/empty", "-s", root/"shell", "-p", "*", "box")
    (root/"borg-1.4").symlink_to(shutil.which("borg"))
    run("install", "-d", "-o", "box", "-m", "700", "/home/borg")
    run("install", "-d", "-m", "755", auth.parent)
    if recovery:
        run("tar", "-xf", recovery/"vault.tar", "-C", admin, "storage", "signer", "vault")
        run("tar", "-xf", recovery/"provider.tar", "-C", root, "server23")
        run("tar", "-xf", recovery/"provider.tar", "-C", "/home", "borg")
        run("chown", "-R", "box", "/home/borg")

    def identity(path):
        if recovery:
            return " ".join(run("ssh-keygen", "-y", "-f", path).split()[:2])
        return key(path)

    storage = identity(admin/"storage")
    (admin/"storage.pub").write_text(storage + "\n")
    auth.write_text(storage + "\n")
    auth.chmod(0o644)
    trust = dict(host="backup-guests-lab", vault="v"*26, storage="box@127.0.0.1",
                 signer=identity(admin/"signer"))
    trust["pin22"]=" ".join(Path("/etc/ssh/ssh_host_ed25519_key.pub").read_text().split()[:2])
    for port in [23]:
        keypath = root / f"server{port}"
        trust[f"pin{port}"] = identity(keypath)
        conf = root/f"sshd{port}"
        conf.write_text(f"ListenAddress 127.0.0.1\nPort {port}\nHostKey {keypath}\nPidFile {root}/pid{port}\n"
                        "PasswordAuthentication no\nAllowUsers box\nDisableForwarding yes\n"
                        "Subsystem sftp internal-sftp\nAuthorizedKeysFile " +
                        (str(auth) if port == 23 else "none") + "\n")
        run(shutil.which("sshd"), "-f", conf, "-E", root/f"log{port}")
    (admin/"profile").write_text(json.dumps(dict(trust=trust, maintenanceItem="m"*26,
                                                 hostAddress="fixture", storageKey=storage)))
    default = admin/".config/backup-admin"
    default.mkdir(parents=True,mode=0o700)
    shutil.copyfile(admin/"profile",default/"profile.json")
    script(admin/"op", """#!/run/current-system/sw/bin/python3
import json, sys
from pathlib import Path
p=Path.home()/"vault"
p.mkdir(exist_ok=True)
if sys.argv[1:] == ["read", "op://"+"v"*26+"/"+"m"*26+"/public key"]:
    print((Path.home()/"storage.pub").read_text().strip())
    sys.exit()
assert sys.argv[sys.argv.index("--vault")+1]=="v"*26
docs=Path.home()/"documents"
docs.mkdir(exist_ok=True)
if sys.argv[1]=="document":
    if sys.argv[2]=="create":
        title=sys.argv[sys.argv.index("--title")+1]
        assert sys.argv[3]=="-" and title==sys.argv[sys.argv.index("--file-name")+1]
        raw=sys.stdin.read()
        assert raw.startswith('{\\n  "') and raw.endswith('\\n')
        body=json.loads(raw)
        ident="d"+f"{len(list(docs.iterdir())):025d}"
        with (docs/ident).open("x") as f:
            json.dump(dict(id=ident,title=title,category="DOCUMENT",vault=dict(id="v"*26),body=body),f)
        if (Path.home()/"lose-document-reply").exists():
            sys.exit(1)
    else:
        assert sys.argv[2]=="get"
        print(json.dumps(json.loads((docs/sys.argv[3]).read_text())["body"]))
    sys.exit()
assert sys.argv[1]=="item"
if sys.argv[2]=="list":
    rows=[json.loads(f.read_text()) for f in p.iterdir()]
    for path in docs.iterdir():
        doc=json.loads(path.read_text())
        del doc["body"]
        rows.append(doc)
    print(json.dumps(rows))
elif sys.argv[2]=="get":
    print((p/sys.argv[3]).read_text())
else:
    assert sys.argv[2]=="create"
    d=json.load(sys.stdin)
    assert d["fields"][0]["value"].startswith('{\\n  "')
    d.update(id=f"{len(list(p.iterdir())):026d}",vault=dict(id="v"*26))
    (p/d["id"]).write_text(json.dumps(d))
    print(json.dumps(d))
""")
    script(admin/"tailscale", '#!/bin/sh\nfor service do :; done\nexec /run/current-system/sw/bin/backup-enroll-relay "$service"\n')
    script(admin/"start", '''#!/bin/sh
set -eu
cd "$HOME"
export PATH="$HOME:/run/current-system/sw/bin"
eval "$(ssh-agent -s)" >/dev/null
trap 'ssh-agent -k >/dev/null' EXIT
ssh-add -q storage signer
"$@"
''')
    run("chown","-R","admin",admin)
    config = dict(workers=1, bbr=False, incremental=True,
                  windows=dict(night="03:15",morning="09:15",afternoon="15:15",evening="21:15"),
                  enrollment=dict(trust=trust,adoptExisting=[]))
    Path("/etc/backup-guests-instances.json").write_text(json.dumps(config))
    checkout = root/"checkout"
    if recovery:
        run("git", "clone", "-q", recovery/"sources.bundle", checkout)
        run("chown", "-R", "nobody", checkout)
    else:
        initialize_checkout(checkout)
    Path("/etc/deploy-guest.json").write_text(json.dumps(dict(checkout=str(checkout),
                                               repository="lab/fixture",fetch_user="nobody")))
    # The lab image ships with the shared pilot timer disabled. Point only
    # the disposable instance unit at this build with no shared credentials.
    override=Path("/run/systemd/system/backup-guests-service@.service.d")
    override.mkdir(parents=True)
    (override/"fixture.conf").write_text("[Service]\nLoadCredential=\nEnvironment=\nExecStart=\nExecStart="+
                                       shutil.which(backup)+" run %i --yes --wait\n")
    Path("/run/systemd/system/backup-guests-rotation@.service").write_text(
        "[Service]\nType=oneshot\nTimeoutStartSec=infinity\nExecStart="+shutil.which(backup)+" rotation-capture %i\n")
    run("systemctl","daemon-reload")
    incus("profile","set","default","security.secureboot=false")


def initialize_checkout(checkout):
    for typ in ("container","virtual-machine"):
        folder = checkout/"guests"/typ
        folder.mkdir(parents=True)
        (folder/"deployment.nix").write_text("""
{ schema = 2; instance_type = "%s"; profile = "default"; root_size = "4GiB";
  volumes.persist = { pool = "fast"; size = "256MiB"; };
  volumes.persist-data = { pool = "bulk"; size = "%s"; };
  nesting = false; cpu = "1"; memory = "768MiB";
  health = [ [ "/bin/test" "-f" "/persist/marker" ] [ "/bin/test" "-f" "/persist-data/marker" ] ];
  backup = { mode = "scheduled"; windows = [ "night" ]; retention.last = 3; };
}
""" % (typ, "1536MiB" if os.environ.get("HOSTLAB_LARGE") == "1" else "256MiB"))
    run("chown","-R","nobody",checkout)
    git = ["runuser","-u","nobody","--","git","-C",checkout]
    run(*git,"init","-q")
    run(*git,"add",".")
    run(*git,"-c","user.name=Lab","-c","user.email=lab@example.invalid","commit","-qm","lab")


class Terminal:
    def __init__(self, *cmd):
        self.fd, slave = pty.openpty()
        self.proc = subprocess.Popen(cmd,stdin=slave,stdout=slave,stderr=slave)
        os.close(slave)
        self.buffer=b""

    def read(self, marker, timeout=120):
        deadline=time.monotonic()+timeout
        while marker not in self.buffer:
            if time.monotonic()>deadline:
                raise RuntimeError(("timeout", marker, self.buffer[-600:]))
            if select.select([self.fd],[],[],1)[0]:
                try:
                    self.buffer+=os.read(self.fd,8192)
                except OSError as exc:
                    raise RuntimeError((marker,self.buffer[-900:])) from exc
        result,self.buffer=self.buffer.split(marker,1)
        return result.decode()

    def answer(self,value):
        os.write(self.fd,(value+"\n").encode())

    def finish(self,timeout=300,allow_setup=False):
        try:
            self.read(b"END-NOT-PRINTED",timeout)
        except RuntimeError:
            if self.proc.wait(timeout=3) and not (allow_setup and self.proc.returncode==3 and b"Guest setup unconfirmed" in self.buffer):
                raise RuntimeError(self.buffer[-1300:])
        os.close(self.fd)


def workstation(*args):
    t=Terminal("runuser","-u","admin","--",admin/"start",shutil.which("backup-admin"),*args)
    t.read(b"receipt signer verified")
    return t


def authorize(output):
    line,=[line for line in output.splitlines() if line.startswith("restrict,command=")]
    assert re.fullmatch(r'restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/hostlab-restore-[a-z-]+-[a-f0-9]{12}" ssh-ed25519 [A-Za-z0-9+/=]+',line)
    if line not in auth.read_text().splitlines():
        with auth.open("a") as f:
            f.write(line+"\n")


def build_image(typ, version):
    alias = f"fixture-{typ}-{version}"
    for image in json.loads(incus("image","list","--format=json")):
        props=image["properties"]
        if any(a["name"]==alias for a in image["aliases"]) or (
                props.get("fixture")==version and props.get("user.service.kind")==typ
                and props.get("user.service.repository")=="lab/fixture"):
            return image["fingerprint"]
    n = {"one": 1, "two": 2, "three": 3, "over-quota": 4, "bad-health": 5,
         "growth": 6, "too-small": 7, "smaller": 8}[version]
    checkout = root/"checkout"
    folder = checkout/"guests"/typ
    (folder/"VERSION").write_text(f"1.0.{n}\n")
    (folder/"VERSION").chmod(0o644)
    if n==3:
        spec=folder/"deployment.nix"
        spec.write_text(spec.read_text().replace("schema = 2;", 'schema = 2; upgrade_via = [ "1.0.2" ];'))
    git=["runuser","-u","nobody","--","git","-C",checkout]
    run(*git,"add",".")
    run(*git,"-c","user.name=Lab","-c","user.email=lab@example.invalid","commit","-qm",f"{typ} {version}")
    rev=run(*git,"rev-parse","HEAD")
    source = root / ("source-" + typ)
    if not source.exists():
        incus("image","export","hostlab-container" if typ=="container" else "hostlab-vm",source)
    metadata=root/("build-"+alias)
    metadata.mkdir()
    run("tar","-xf",source,"-C",metadata)
    definition = metadata/"metadata.yaml"
    definition.write_text(re.sub(r"^expiry_date: .*","",definition.read_text(),flags=re.M)
                          .replace("properties:", "properties:\n  fixture: "+version,1))
    archive=root/(alias+".tar")
    run("tar","-cf",archive,"-C",metadata,"metadata.yaml","templates")
    incus("image","import",archive,str(source)+".root","--alias",alias,
          f"user.service.version=1.0.{n}", f"user.service.artifact-{n}=verified",
          "user.service.kind="+typ,"user.service.repository=lab/fixture","user.service.revision="+rev)
    images=json.loads(incus("image","list","--format=json"))
    image,=[entry for entry in images if any(a["name"]==alias for a in entry["aliases"])]
    return image["fingerprint"]


def create(typ, name=None, secondary="persist-data"):
    name=name or "hostlab-restore-"+typ
    fp=build_image(typ,"one")
    command=[deploy,"create","prod",name,fp]
    print(run(*command,"--plan"),flush=True)
    rows=json.loads(run(deploy,"status","prod",name,"--json"))["services"]
    if not rows or rows[0]["phase"]=="retired":
        preview=json.loads(run(*command,"--plan","--json"))
        assert preview["phase"]=="plan" and preview["image"]==fp
        result=subprocess.run([*command,"--json"],capture_output=True,text=True,stdin=subprocess.DEVNULL)
        assert result.returncode==3 and json.loads(result.stdout)["phase"]=="escrow",result.stderr
        assert not json.loads(incus("list",name,"--format=json"))
    row=json.loads(run(deploy,"status","prod",name,"--json"))["services"][0]
    assert row["phase"] in ("escrow","provision")
    wizard=Terminal(deploy,"resume","prod",name)
    if row["phase"]=="escrow":
        wizard.read(b"[y/N] > ")
        wizard.answer("y")
        wizard.read(b"trusted workstation.")
        client=workstation("enroll","profile",name)
        message=client.read(b"[y/N] > ")
        if "restrict,command=" in message:
            authorize(message)
        client.answer("y")
        client.finish()
        print("Signed enrollment complete",flush=True)
    finish_create(name, wizard, secondary=secondary)


def finish_create(name, wizard, after_init=None, secondary="persist-data"):
    assert secondary in ("persist-data", "data")
    # Debian fixtures emulate the Nix guest initialization binary and
    # canonical per-volume identity markers. /run is noexec on Debian VMs.
    wizard.read(b"initializing persistent state",180)
    for _ in range(45):
        try:
            incus("exec",name,"--","sh","-ec", f"""
mkdir -p /run/current-system/sw/bin
ln -sf /bin/test /run/current-system/sw/bin/test
printf '#!/bin/sh\\nset -e\\necho primary >/persist/marker\\necho secondary >/{secondary}/marker\\n' >/usr/local/bin/guest-state
echo "echo prod:{name}:persist:{name}-persist > /persist/.incus-service-volume" >>/usr/local/bin/guest-state
echo "echo prod:{name}:{secondary}:{name}-{secondary} > /{secondary}/.incus-service-volume" >>/usr/local/bin/guest-state
chmod +x /usr/local/bin/guest-state
ln -sf /usr/local/bin/guest-state /run/current-system/sw/bin/guest-state
""")
            break
        except subprocess.CalledProcessError:
            time.sleep(1)
    if after_init:
        after_init(wizard)
    wizard.finish(600,allow_setup=True)
    print(run(deploy,"status","prod",name,"--json"))


def rotate(typ):
    name="hostlab-restore-"+typ
    fp=build_image(typ,"two")
    rotation=subprocess.run([deploy,"upgrade","prod",name,fp,"--yes-resources"],capture_output=True,text=True)
    assert rotation.returncode==0 or (rotation.returncode==3 and "Guest setup unconfirmed" in rotation.stdout),rotation.stderr[-1000:]
    assert incus("config","get",name,"volatile.base_image")==fp
    assert json.loads(run(deploy,"status","prod",name,"--json"))["services"][0]["phase"]=="protected"


def retire(typ):
    name="hostlab-restore-"+typ
    binding,=[json.loads(p.read_text()) for p in registry.glob("*.json")
              if json.loads(p.read_text())["name"]==name and not json.loads(p.read_text())["retired"]]
    sid=binding["id"]
    assert binding["attested"] and binding["repo"]
    run(deploy,"remove","prod",name,"--yes-data-loss")
    assert not json.loads(incus("list",name,"--format=json"))
    assert json.loads((registry/(sid+".json")).read_text())["retired"]
    # Remove just this synthetic writer from the fixture's authority.
    directory=Path("/var/lib/incus-backup-credentials")/sid
    if binding.get("generation"):
        directory /= binding["generation"]
    keyblob=(directory/"ssh-key.pub").read_text().split()[1]
    entries=auth.read_text().splitlines()
    kept=[line for line in entries if keyblob not in line]
    assert len(kept)==len(entries)-1
    auth.write_text("\n".join(kept)+"\n")
    denied=subprocess.run(["ssh","-F","/dev/null","-i",directory/"ssh-key","-oBatchMode=yes",
                    "-oUserKnownHostsFile="+str(directory/"known-hosts"),"-oStrictHostKeyChecking=yes",
                    "-p","23","box@127.0.0.1","pwd"],capture_output=True)
    assert denied.returncode==255 and b"Permission denied" in denied.stderr
    print("Retired and confirmed writer denial",name,flush=True)


def loss():
    assert not json.loads(incus("list","--format=json"))
    entries=[json.loads(p.read_text()) for p in registry.glob("*.json")]
    assert entries and all(b["retired"] and b["name"].startswith("hostlab-restore-") for b in entries)
    assert len(auth.read_text().splitlines())==1
    assert not Path("/var/lib/incus-backup/journals/.lifecycle").exists()
    for image in json.loads(incus("image","list","--format=json")):
        if image["properties"].get("user.service.repository")=="lab/fixture":
            incus("image","delete",image["fingerprint"])
    # Quarantine host and workstation state without destroying test evidence.
    for path in [Path("/var/lib/incus-backup"),Path("/var/lib/incus-backup-credentials"),
                 Path("/var/cache/incus-backup"),admin/".local"]:
        if path.exists():
            path.rename(path.parent/(".isolated-"+path.name))
    print("Isolated all previous host credentials, journals, registry, images and client state")


def restore(typ, name=None, selected=None, interrupt=False, secondary="persist-data"):
    name=name or "hostlab-restore-"+typ
    # Read only the synthetic vault. No previous host or workstation files.
    candidates = (json.loads(json.loads(f.read_bytes())["fields"][0]["value"])
                  for f in (admin/"vault").iterdir())
    record, = [r for r in candidates if r["service"] == name and
               (selected is None or r["service_id"] == selected)]
    sid,repo=record["service_id"],record["repository"]
    catalog=workstation("recover-host","--plan","profile",sid)
    catalog.finish()
    points=re.findall(r"backup-guests-lab--prod--"+name+r"--backup-guests-[0-9]+-[0-9]+",catalog.buffer.decode())
    assert points
    point=sorted(points)[-1]
    client=workstation("recover-host","profile",sid,point)
    client.read(b"[y/N] > ")
    wizard=Terminal(backup,"recover-host",name,sid,repo)
    wizard.read(b"[y/N] > ")
    wizard.answer("y")
    wizard.read(b"trusted workstation.")
    client.answer("y")
    message=client.read(b"code shown on the host > ")
    if "restrict,command=" in message:
        authorize(message)
    wizard.read(b"Recovery code ")
    code=wizard.read(b"\r\n")
    if interrupt:
        client.answer("wrong-code")
        for session in (client,wizard):
            try:
                session.finish(45)
            except RuntimeError:
                assert session.proc.returncode != 0
                os.close(session.fd)
            else:
                raise AssertionError("interrupted import accepted")
        assert not (registry/(sid+".json")).exists()
        assert (registry/(".recover-"+sid)).exists()
        print("Interrupted import before approval",sid,flush=True)
        return
    client.answer(code)
    client.finish()
    wizard.finish()
    print("Independent recovery import",name,flush=True)
    cmd=[backup,"restore","prod",name,point,"--service-id",sid]
    print(run(*cmd,"--plan"),flush=True)
    apply=Terminal(*cmd)
    apply.read(b"[y/N]")
    apply.answer("y")
    apply.finish(900)
    for role, expected in [("persist","primary"),(secondary,"secondary")]:
        assert incus("exec",name,"--","cat",f"/{role}/marker")==expected
        if typ=="virtual-machine":
            assert incus("exec",name,"--","findmnt","-n","-o","FSTYPE","--mountpoint","/"+role)=="virtiofs"
    assert json.loads(run(deploy,"status","prod",name,"--json"))["services"][0]["phase"]=="protected"
    incus("exec",name,"--","sh","-ec",f"echo restored-{name} >/persist/sentinel")
    print("Verified restored volumes and post-restore point",name,point,flush=True)


def recreate(typ):
    service="hostlab-restore-"+typ
    old,=[json.loads(p.read_text()) for p in registry.glob("*.json")
          if json.loads(p.read_text())["name"]==service and not json.loads(p.read_text())["retired"]]
    retire(typ)
    create(typ)
    rows=[json.loads(p.read_text()) for p in registry.glob("*.json")
          if json.loads(p.read_text())["name"]==service]
    fresh,=[r for r in rows if not r["retired"]]
    assert any(r["id"]==old["id"] and r["retired"] and r["repo"]==old["repo"] for r in rows)
    assert fresh["repo"]!=old["repo"] and fresh["id"][:12]!=old["id"][:12]
    print("Name reuse created an independent service and repository",service)


def offline(count=2):
    services=json.loads(run(deploy,"status","prod","--json"))["services"]
    assert len(services)==count and all(r["phase"]=="protected" for r in services)
    config=Path("/etc/backup-guests-instances.json")
    settings=json.loads(config.read_text())
    before=set()
    for row in services:
        before.update(p["archive"] for p in json.loads(run(backup,"history",row["name"],"--json")))
    due=(int(time.time())//60+1)*60
    settings["windows"]["night"]=time.strftime("%H:%M",time.localtime(due))
    config.write_text(json.dumps(settings))
    time.sleep(max(0,due+1-time.time()))
    run(backup,"dispatch","night")
    for row in services:
        name=row["name"]
        point,=[p for p in json.loads(run(backup,"history",name,"--json")) if p["archive"] not in before]
        sid=point["manifest"]["binding"]["service_id"]
        binding=json.loads((registry/(sid+".json")).read_text())
        base=Path("/var/lib/incus-backup-credentials")/sid
        if binding.get("generation"):
            base /= binding["generation"]
        env=dict(PATH=os.environ["PATH"],HOME="/root",BORG_REMOTE_PATH="borg-1.4",
                 BORG_RSH=f"ssh -F /dev/null -i {base}/ssh-key -oIdentityAgent=none -oIdentitiesOnly=yes -oStrictHostKeyChecking=yes -oUserKnownHostsFile={base}/known-hosts",
                 BORG_PASSCOMMAND=f"cat {base}/passphrase")
        archive=f"ssh://box@127.0.0.1:23/./borg/{name}-{sid[:12]}::"+point["archive"]
        output=subprocess.check_output(["borg","extract","--stdout",archive,"volumes/persist/sentinel"],env=env)
        assert output==("restored-"+name+"\n").encode()
        print("Offline scheduled capture and sentinel extraction passed",name)


if __name__=="__main__":
    if not __debug__:
        raise SystemExit("test assertions must be enabled")
    os.umask(0o077)
    assert os.geteuid()==0 and Path("/etc/incus-backup-synthetic-host-lab").exists()
    assert run("hostname","-s")=="backup-guests-lab"
    if sys.argv[1:]==["setup"]:
        setup()
    elif sys.argv[1:]==["offline"]:
        offline()
    elif sys.argv[1:]==["loss"]:
        loss()
    elif len(sys.argv)==3 and sys.argv[2] in ("container","virtual-machine"):
        {"rotate":rotate,"retire":retire,"restore":restore,"recreate":recreate}[sys.argv[1]](sys.argv[2])
    elif sys.argv[1] in ("container","virtual-machine"):
        create(sys.argv[1])
    else:
        raise SystemExit("expected setup, container or virtual-machine")
