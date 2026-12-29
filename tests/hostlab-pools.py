"""Exercise service pool moves on a fresh nested backup-lab VM only."""
import os
from pathlib import Path
import runpy
import subprocess
import sys

fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-unbacked.py")))
lab, run, incus, root = (fixture[k] for k in ("lab", "run", "incus", "root"))


def guid(pool, volume):
    return run("zfs", "get", "-Hp", "-o", "value", "guid", f"{pool}/custom/prod_{volume}")


def exercise(kind, local):
    name = "hostlab-restore-" + kind
    file = root / "checkout" / "guests" / kind / "deployment.nix"
    spec = file.read_text().replace("persist-data", "data")
    spec = spec.replace('pool = "fast"; ', "").replace('pool = "bulk"; ', "")
    if local:
        spec = spec.replace("volumes.data = {", "volumes.data = { backup = false;")
    file.write_text(spec)
    lab["create"](kind, secondary="data")
    roles = ("persist", "data")
    source = "fast"
    for version, dest in [("two", "bulk"), ("growth", "fast")]:
        before = {role: guid(source, f"{name}-{role}") for role in roles}
        file.write_text(spec.replace('size = "256MiB"', f'pool = "{dest}"; size = "{320 if dest == "bulk" else 288}MiB"'))
        fp = lab["build_image"](kind, version)
        result = subprocess.run([lab["deploy"], "upgrade", "prod", name, fp, "--yes-resources"],
                                capture_output=True, text=True)
        assert result.returncode == 0 or (result.returncode == 3 and "Guest setup unconfirmed" in result.stdout), (result.stdout[-900:], result.stderr[-1800:])
        point = incus("config", "get", name, "user.service.accepted-trial")
        assert point.startswith("pre-upgrade-")
        fixture["ready"](name)
        for role, marker in zip(roles, ("primary", "secondary")):
            vol = f"{name}-{role}"
            assert incus("config", "device", "get", name, role, "pool") == dest
            assert incus("exec", name, "--", "cat", f"/{role}/marker") == marker
            assert guid(dest, vol) != before[role]
            retained = f"{name[:22]}-{role}-retained-{point.removeprefix('pre-upgrade-')}"
            assert guid(source, retained) == before[role]
            ds = f"{dest}/custom/prod_{vol}"
            snaps = run("zfs", "list", "-Hr", "-t", "snapshot", "-o", "name", ds).splitlines()
            assert [s for s in snaps if "@snapshot-pre-upgrade-" in s] == [f"{ds}@snapshot-{point}"], snaps
            assert not any("@snapshot-move-" in s for s in snaps)
        print("Verified", kind, source, "to", dest, flush=True)
        if local:
            preview = [lab["backup"], "restore", "prod", name, point, "--plan"]
            assert "earlier Borg" not in run(*preview)
            fixture["local_restore"](name, guid(dest, f"{name}-data"), preview)
            run("backup-guests", "with-lock", "--", "incus", "stop", name, "--project", "prod", "--timeout", "100")
            return
        source = dest
        if kind == "virtual-machine":
            break  # Exercise cold recovery directly onto bulk.
    # Drop only the synthetic shutdown set to force the earlier archive.
    for role in roles:
        run(lab["backup"], "with-lock", "--", "incus", "--project", "prod",
            "storage", "volume", "snapshot", "delete", dest, f"{name}-{role}", point)
    preview = run(lab["backup"], "restore", "prod", name, point, "--plan")
    original = "fast" if dest == "bulk" else "bulk"
    assert "earlier Borg" in preview and all(
        f"Restore /{role} into fresh {original}/{name}-{role}" in preview for role in roles
    ), preview
    print("Verified earlier backup targets", original, flush=True)
    lab["retire"](kind)


if __name__ == "__main__":
    if not __debug__ or os.geteuid() or not Path("/etc/incus-backup-synthetic-host-lab").exists():
        raise SystemExit("Requires a disposable backup lab with assertions enabled")
    assert run("hostname", "-s") == "backup-guests-lab"
    os.umask(0o077)
    lab["setup"]()
    kinds = ("container", "virtual-machine")
    local = sys.argv[1:] == ["--local"]
    for kind in kinds:
        exercise(kind, local)
    if local:
        sys.exit(0)
    lab["loss"]()
    for kind in kinds:
        lab["restore"](kind, secondary="data")
        name = "hostlab-restore-" + kind
        for role in ("persist", "data"):
            assert incus("config", "device", "get", name, role, "pool") == ("bulk" if kind == "virtual-machine" else "fast")
        run("backup-guests", "with-lock", "--", "incus", "stop", name, "--project", "prod", "--timeout", "100")
        print("Verified pool-aware offsite recovery", kind, flush=True)
