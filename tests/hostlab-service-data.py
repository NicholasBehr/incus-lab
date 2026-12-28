"""Run on a fresh, nested backup-lab VM with hostlab Debian aliases only."""
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys

lab = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
run, incus, root = (lab[k] for k in ("run", "incus", "root"))
name = "hostlab-restore-container"


def layout(kind, guard=None):
    file = root / "checkout" / "guests" / kind / "deployment.nix"
    spec = file.read_text().replace("volumes.persist-data = {", "volumes.data = { backup = true;")
    spec = spec.replace("/persist-data/marker", "/data/marker")
    if guard:
        # The disposable Debian root has no Nix closure. Exercise the actual
        # guest-state binary against the Incus socket on each new test root.
        command = f"test -e {guard} || tar xf /persist/guard.tar -C /; cp /persist/guest-state.json /etc/guest-state.json; {guard} prepare"
        spec = spec.replace("health = [", 'health = [ [ "/bin/sh" "-ec" ' + json.dumps(command) + ' ]')
    file.write_text(spec)


def migrate(package):
    libcurl = Path(shutil.which("curl")).resolve()
    deps = run("nix-store", "-qR", package, libcurl.parents[1]).splitlines()
    archive = root / "guard.tar"
    subprocess.run(["tar", "-cf", archive, "-C", "/", *(p.lstrip("/") for p in deps)], check=True)
    config = root / "guest-state.json"
    config.write_text(json.dumps(dict(identity_client=str(libcurl), project="", service="",
                                      secondary=True, instance_type="container")))
    for src in (archive, config):
        incus("file", "push", src, f"{name}/persist/{src.name}")
    layout("container", package / "bin/guest-state")
    guid = lambda suffix: run("zfs", "get", "-H", "-o", "value", "guid",
                              f"bulk/custom/prod_{name}-{suffix}")
    original = guid("persist-data")
    lab["rotate"]("container")
    assert guid("data") == original
    assert incus("exec", name, "--", "cat", "/data/marker") == "secondary"
    assert incus("exec", name, "--", "cat", "/data/.incus-service-volume") == f"prod:{name}:data:{name}-data"
    print("Verified data rename, guest marker and unchanged filesystem GUID", flush=True)


if __name__ == "__main__":
    if not __debug__ or os.geteuid() or not Path("/etc/incus-backup-synthetic-host-lab").exists():
        raise SystemExit("Requires a disposable backup lab with assertions enabled")
    assert run("hostname", "-s") == "backup-guests-lab"
    os.umask(0o077)
    lab["setup"]()
    lab["create"]("container")
    migrate(Path(sys.argv[1]))
    lab["retire"]("container")
    layout("virtual-machine")
    lab["create"]("virtual-machine", secondary="data")
    lab["retire"]("virtual-machine")
    lab["loss"]()
    lab["restore"]("container", secondary="data")
    run("backup-guests", "with-lock", "--", "incus", "stop", name, "--project", "prod", "--timeout", "100")
    lab["restore"]("virtual-machine", secondary="data")
