"""Run only in a clean nested backup-lab with disposable Debian aliases."""
import os
from pathlib import Path
import runpy
import subprocess
import sys
import time

lab = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
run, incus, root = (lab[k] for k in ("run", "incus", "root"))


def guid(name):
    return run("zfs", "get", "-H", "-o", "value", "guid", f"bulk/custom/prod_{name}-data")


def ready(name):
    for _ in range(60):
        result = subprocess.run(["incus", "--project", "prod", "exec", name, "--", "true"], capture_output=True)
        if result.returncode == 0:
            return
        if b"agent isn't currently running" not in result.stderr:
            result.check_returncode()
        time.sleep(1)
    raise TimeoutError(name)


def local_restore(name, original, preview):
    ready(name)
    incus("exec", name, "--", "sh", "-ec", "touch /persist/later /data/later")
    run(*preview[:-1], "--yes-data-loss")
    ready(name)
    incus("exec", name, "--", "sh", "-ec",
          "test -f /persist/marker && test -f /data/marker && test ! -e /persist/later && test ! -e /data/later")
    assert guid(name) != original
    rollback = incus("config", "get", name, "user.service.recovery-point")
    assert rollback.startswith("pre-rollback-")
    retained = f"{name[:22]}-data-retained-{rollback.removeprefix('pre-rollback-')}"
    assert run("zfs", "get", "-H", "-o", "value", "guid", f"bulk/custom/prod_{retained}") == original
    print("Verified paired local rollback and preservation of newer data", name, flush=True)


def exercise(kind, local=False):
    name = "hostlab-restore-" + kind
    file = root / "checkout" / "guests" / kind / "deployment.nix"
    spec = file.read_text().replace("volumes.persist-data = {", "volumes.data = { backup = false;")
    spec = spec.replace("/persist-data/marker", "/data/marker")
    file.write_text(spec)
    lab["create"](kind, secondary="data")
    original = guid(name)
    prior = None
    for version, size in [("two", 320), ("growth", 288)]:
        file.write_text(spec.replace('pool = "bulk"; size = "256MiB"', f'pool = "bulk"; size = "{size}MiB"'))
        fp = lab["build_image"](kind, version)
        result = subprocess.run([lab["deploy"], "upgrade", "prod", name, fp, "--yes-resources"],
                                capture_output=True, text=True)
        assert result.returncode == 0 or (result.returncode == 3 and "Guest setup unconfirmed" in result.stdout), result.stderr[-1800:]
        point = incus("config", "get", name, "user.service.accepted-trial")
        assert point.startswith("pre-upgrade-") and point != prior
        assert guid(name) == original
        for pool, role in [("fast", "persist"), ("bulk", "data")]:
            ds = f"{pool}/custom/prod_{name}-{role}"
            snaps = run("zfs", "list", "-Hr", "-t", "snapshot", "-o", "name", ds).splitlines()
            assert [s for s in snaps if "@snapshot-pre-upgrade-" in s] == [f"{ds}@snapshot-{point}"], snaps
            if role == "data":
                assert not any("@snapshot-backup-guests-" in s for s in snaps)
                assert int(run("zfs", "get", "-Hp", "-o", "value", "quota", ds)) == size * 1024**2
        prior = point
        print("Verified paired retention and quota", kind, size, flush=True)
    preview = [lab["backup"], "restore", "prod", name, point, "--plan"]
    assert "earlier Borg" not in run(*preview)
    if local:
        local_restore(name, original, preview)
        return
    # Simulate loss of the synthetic local shutdown set before approval.
    for pool, role in [("fast", "persist"), ("bulk", "data")]:
        run(lab["backup"], "with-lock", "--", "incus", "--project", "prod",
            "storage", "volume", "snapshot", "delete", pool, f"{name}-{role}", point)
    fallback = run(*preview)
    assert "earlier Borg" in fallback and "Reuse the existing unbacked" in fallback, fallback
    print("Verified local preference and paired offsite fallback", kind, flush=True)
    ready(name)
    incus("exec", name, "--", "touch", "/data/keep")
    lab["retire"](kind)
    assert guid(name) == original
    return original


if __name__ == "__main__":
    if not __debug__ or os.geteuid() or not Path("/etc/incus-backup-synthetic-host-lab").exists():
        raise SystemExit("Requires a disposable backup lab with assertions enabled")
    assert run("hostname", "-s") == "backup-guests-lab"
    os.umask(0o077)
    lab["setup"]()
    if sys.argv[1:] == ["--local"]:
        for kind in ("container", "virtual-machine"):
            exercise(kind, local=True)
            run("backup-guests", "with-lock", "--", "incus", "stop", "hostlab-restore-" + kind,
                "--project", "prod", "--timeout", "100")
        sys.exit(0)
    original = {kind: exercise(kind) for kind in ("container", "virtual-machine")}
    lab["loss"]()
    for kind, before in original.items():
        name = "hostlab-restore-" + kind
        lab["restore"](kind, secondary="data")
        assert guid(name) == before
        incus("exec", name, "--", "test", "-f", "/data/keep")
        run("backup-guests", "with-lock", "--", "incus", "stop", name, "--project", "prod", "--timeout", "100")
        print("Verified recovery preserved unbacked data", kind, flush=True)
