"""Run after hostlab-bootstrap.py creates both guests, on its isolated loopback fixture only."""
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import time

fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
run, Terminal = fixture["run"], fixture["Terminal"]
config = Path("/etc/backup-guests-instances.json")
base = Path("/var/lib/incus-backup")
app = "hostlab-restore-container"
vm = "hostlab-restore-virtual-machine"


def report(*args, ok=True):
    result = subprocess.run(["backup-guests", *args, "--json"], capture_output=True, text=True)
    assert (result.returncode == 0) == ok, (args, result.returncode, result.stderr)
    data = json.loads(result.stdout)
    assert data["schema"] == 1
    assert data["healthy"] == ok
    return {row["name"]: row for row in data["services"]}


def cancellation():
    name = "hostlab-restore-unused"
    fp = fixture["build_image"]("container", "one")
    result = subprocess.run(["deploy-guest","create","prod",name,fp,"--json"],
                            capture_output=True, text=True, stdin=subprocess.DEVNULL)
    assert result.returncode == 3 and json.loads(result.stdout)["phase"] == "escrow"
    assert report("health",name,ok=False)[name]["phase"] == "escrow"
    command = ["deploy-guest","cancel","prod",name]
    assert "Unused reservation" in run(*command,"--plan")
    cancel = Terminal(*command)
    cancel.read(b"[y/N]")
    cancel.answer("y")
    cancel.finish()
    assert name not in report("health")
    assert subprocess.run(["deploy-guest","cancel","prod",app,"--plan"],capture_output=True).returncode
    print("Unused reservation cancelled. Live service cancellation refused.",flush=True)


def check():
    initial = report("migration","status")
    assert set(initial) == {app,vm}
    assert all(r["catalog"]=="matched" and r["signed"] for r in initial.values())
    for name,row in initial.items():
        assert row["last_capture"] and row["full_read"] and row["next_window"]
        assert "Existing service" in run("backup-guests","onboard",name,"--plan")
        assert report("health",name)[name]["catalog"] == "unchecked"
    print("Both signed recovery pairs matched. Local health uses no remote catalog.",flush=True)
    cancellation()
    binding = json.loads((base/"instances"/(initial[app]["service_id"]+".json")).read_bytes())
    receipt = base/("verified-"+binding["repo"]+".json")
    original = receipt.read_bytes()
    try:
        data = json.loads(original)
        data["full_read"] = int(time.time())-41*86400
        receipt.write_text(json.dumps(data))
        assert report("health",ok=False)[app]["verification"] == "expired"
        rows = json.loads(run("deploy-guest","status","prod",app,"--json"))["services"]
        assert rows[0]["phase"] == "capture"
        data["full_read"] = int(time.time())
        data["id"] = "0"*64
        receipt.write_text(json.dumps(data))
        result = report("doctor",ok=False)
        assert result[app]["catalog"]=="failed" and result[vm]["catalog"]=="matched"
    finally:
        receipt.write_bytes(original)
    print("Expired baseline and changed archive ID rejected. Healthy sibling still checked.",flush=True)
    repo = Path("/home")/initial[app]["repository"]
    assert repo.parent == Path("/home/borg") and repo.name.startswith(app+"-")
    repo.chmod(0)
    try:
        result = subprocess.run(["backup-guests","verify"],capture_output=True,text=True)
        assert result.returncode and "Checking "+vm in result.stdout
        assert app in result.stderr
    finally:
        repo.chmod(0o700)
    print("Inaccessible repository failed fleet verification without starving sibling.",flush=True)
    assert report("doctor")[app]["healthy"]


def onboard():
    name="hostlab-restore-existing"
    image=fixture["build_image"]("container","one")
    revision=fixture["incus"]("config","get",app,"user.service.revision")
    def locked(*args):
        run("backup-guests","with-lock","--","incus","--project","prod",*args)
    locked("init",image,name,"-c","user.service.kind=container","-c","user.service.project=prod",
           "-c","user.service.revision="+revision,"-d","root,size=4GiB")
    for mount,pool in (("persist","fast"),("persist-data","bulk")):
        source=name+"-"+mount
        locked("storage","volume","create",pool,source,"size=256MiB")
        locked("config","device","add",name,mount,"disk","pool="+pool,"source="+source,"path=/"+mount)
    locked("start",name)
    fixture["incus"]("exec",name,"--","sh","-ec","echo existing >/persist/marker; echo kept >/persist-data/marker")
    before=fixture["incus"]("config","get",name,"volatile.uuid")
    assert report("health",name,ok=False)[name]["protection"]=="enroll"
    assert "Existing service" in run("backup-guests","onboard",name,"--plan")
    wizard=Terminal("backup-guests","onboard",name)
    wizard.read(b"[y/N] > ")
    wizard.answer("y")
    wizard.read(b"trusted workstation.")
    client=fixture["workstation"]("enroll")
    client.read(b"Select a number or Enter to cancel > ")
    client.answer("1")
    message=client.read(b"[y/N] > ")
    assert name in message
    fixture["authorize"](message)
    client.answer("y")
    client.finish()
    wizard.read(b"[y/N]")
    wizard.answer("y")
    wizard.finish(600)
    assert report("migration","status",name)[name]["catalog"]=="matched"
    assert fixture["incus"]("config","get",name,"volatile.uuid")==before
    assert fixture["incus"]("exec",name,"--","cat","/persist/marker")=="existing"
    assert fixture["incus"]("exec",name,"--","cat","/persist-data/marker")=="kept"
    print("Existing service enrolled with the workstation menu, identity and volumes preserved.",flush=True)


def retired():
    fixture["retire"]("container")
    rows = report("health")
    assert rows[app]["phase"]=="retired" and rows[vm]["phase"]=="protected"
    output = run("backup-guests","verify")
    assert "Checking "+vm in output and app not in output
    print("Retired writer denied, active VM verified.",flush=True)


if __name__ == "__main__":
    if not __debug__ or os.geteuid() or not Path("/etc/incus-backup-synthetic-host-lab").is_file():
        raise SystemExit("disposable root fixture required")
    assert run("hostname","-s")=="backup-guests-lab"
    assert json.loads(config.read_bytes())["enrollment"]["trust"]["storage"]=="box@127.0.0.1"
    os.umask(0o077)
    if sys.argv[1:]==["check"]:
        check()
    elif sys.argv[1:]==["onboard"]:
        onboard()
    elif sys.argv[1:]==["retire"]:
        retired()
    else:
        raise SystemExit("expected check, onboard or retire")
