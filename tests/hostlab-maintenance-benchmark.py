#!/usr/bin/env python3
"""Mutating benchmark. Run only on a fresh disposable backup host lab."""
import argparse
import errno
import hashlib
import json
import os
from pathlib import Path
import pty
import socket
import statistics
import subprocess
import tempfile
import time
import uuid

HOST = "backup-guests-lab"
REPO = "ssh://borg@10.78.0.3/./repo"
ROOT = Path("/var/lib/incus-backup/journals")


def command(*args, env=None, cwd=None, expected=0):
    p = subprocess.run(args, capture_output=True, env=env, cwd=cwd, timeout=300)
    if p.returncode != expected:
        raise RuntimeError(f"{args[0]} exited {p.returncode}: {p.stderr.decode()}")
    return p.stdout


def export(binary):
    # The record and its digest never leave this process.
    master, slave = pty.openpty()
    with subprocess.Popen([binary, "recovery-export"], stdin=slave, stdout=slave,
                          stderr=subprocess.DEVNULL) as child:
        os.close(slave)
        data = bytearray()
        try:
            while chunk := os.read(master, 8192):
                data.extend(chunk)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
        finally:
            os.close(master)
        if child.wait() or b"BORG_KEY " not in data or b"end passphrase" not in data:
            raise RuntimeError("synthetic recovery export failed")
        return hashlib.sha256(data).digest()


def maintenance(binary, timed, points, settings):
    # Never duplicate an encrypted Borg repository or reuse its nonce state.
    repo = REPO + uuid.uuid4().hex
    append = dict(settings, BORG_REPO=repo)
    full = dict(append, BORG_RSH=append["BORG_RSH"].replace("/root/borg-backup-key", "/root/borg-hostlab-key"))
    command("borg", "init", "--encryption=repokey", repo, env=full)
    with tempfile.TemporaryDirectory() as tmp:
        image = points[0]["manifest"]["recovery_metadata"]["image_archive"]
        image_dir = Path(tmp, "image")
        image_dir.mkdir()
        command("borg", "extract", f"{REPO}::{image}", env=settings, cwd=image_dir)
        record = json.loads((image_dir / "image.json").read_text())
        command("borg", "create", f"{repo}::{image}", "image.json", *record["files"],
                env=append, cwd=image_dir)
        for source in points:
            template = source["manifest"]
            name = template["instance"]
            stage = Path(tmp, name)
            stage.mkdir()
            command("borg", "extract", "--numeric-ids", f"{REPO}::{source['archive']}",
                    env=settings, cwd=stage)
            for number in range(1, 4):
                point = f"backup-guests-bench-{number}"
                manifest = dict(template, recovery_point=point)
                manifest["volumes"] = [dict(v, snapshot=point) for v in template["volumes"]]
                (stage / "manifest.json").write_text(json.dumps(manifest))
                # Unique chunks give compaction work even with identical base fixtures.
                (stage / "volumes/persist/payload").write_bytes(os.urandom(1024 * 1024))
                command("borg", "create", "--timestamp", f"2020-01-01T00:00:0{number}",
                        f"{repo}::{HOST}--prod--{name}--{point}", "manifest.json", "config",
                        "volumes/persist", "volumes/persist-data", env=append, cwd=stage)

    def inventory():
        return {a["name"]: a["id"] for a in json.loads(
            command("borg", "list", "--json", repo, env=append))["archives"]}

    original = inventory()
    assert len(original) == 10
    timed("prune", command, binary, "prune", "--yes", env=append)
    kept = {k: v for k, v in original.items() if not k.endswith("-2")}
    assert inventory() == kept
    timed("remove", command, binary, "remove", "hostlab-app", "--yes-data-loss", env=append)
    kept = {k: v for k, v in kept.items() if "--hostlab-app--" not in k}
    assert inventory() == kept
    timed("compact", command, binary, "compact", env=full)
    assert inventory() == kept
    command("borg", "check", "--verify-data", repo, env=full)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("candidate")
    parser.add_argument("capture")
    parser.add_argument("interrupt")
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    if (not __debug__ or not Path("/etc/incus-backup-synthetic-host-lab").is_file()
            or socket.gethostname().split(".")[0] != HOST or args.rounds < 1
            or any(k.startswith("BORG_") for k in os.environ)):
        parser.error("requires a clean synthetic host lab")
    config = json.loads(Path("/etc/backup-guests-environment.json").read_text())
    recovery = json.loads(Path("/etc/backup-guests-recovery.json").read_text())
    if (config["BORG_REPO"] != REPO or "/root/borg-backup-key" not in config["BORG_RSH"]
            or recovery["state_dir"] != "/persist/bench"
            or Path("/persist/bench/repository").read_text().strip() != REPO):
        parser.error("unexpected lab credentials")
    settings = dict(os.environ, **{k: v for k, v in config.items() if v})
    points = [json.loads(command(args.baseline, "history", service, "--json"))[0]
              for service in ("hostlab-app", "hostlab-db", "hostlab-stopped")]
    if len({p["manifest"]["recovery_metadata"]["image_archive"] for p in points}) != 1:
        parser.error("fixtures must share one retained image")
    samples = {}
    expected_export = export(args.baseline)
    for iteration in range(args.rounds):
        for index in (iteration % 2, 1 - iteration % 2):
            binary = [args.baseline, args.candidate][index]

            def timed(label, operation, *params, **kw):
                start = time.monotonic()
                result = operation(*params, **kw)
                duration = time.monotonic() - start
                samples.setdefault(label, [[], []])[index].append(duration)
                print(iteration, index, label, round(duration, 4), flush=True)
                return result

            if timed("recovery-export", export, binary) != expected_export:
                raise RuntimeError("recovery record mismatch")
            timed("with-lock", command, binary, "with-lock", "--", "true")
            timed("require-backup", command, binary, "with-lock", "--require-backup",
                  "hostlab-app", "0", "--", "sh", "-ec", 'test -n "$INCUS_BACKUP_RECOVERY_POINT"')
            command(binary, "with-lock", "--", "false", expected=1)
            marker = json.loads((ROOT / ".lifecycle").read_text())
            if marker["command"] != ["false"]:
                raise RuntimeError("unexpected lifecycle marker")
            timed("resolve-lifecycle", command, binary, "resolve-lifecycle", marker["id"])
            point = "backup-guests-fault-" + uuid.uuid4().hex
            command(args.capture, "hostlab-app", ROOT, point,
                    env=dict(settings, HOSTLAB_CAPTURE_FAULT="before-stop"), expected=99)
            timed("abandon-capture", command, binary, "abandon-capture", "hostlab-app", point)
            assert json.loads((ROOT / f"prod-hostlab-app-{point}/state.json").read_text())["phase"] == "abandoned"
            timed("backup-stopped", command, binary, "with-lock", "--backup-stopped",
                  "hostlab-stopped", "--", "sh", "-ec", 'test -n "$INCUS_BACKUP_RECOVERY_POINT"')
            point = "backup-guests-replay-" + uuid.uuid4().hex
            command(args.capture, "hostlab-app", ROOT, point)
            command(args.interrupt, env=settings, expected=99)
            timed("archived-replay", command, binary, "run", "hostlab-app", "--yes")
            assert json.loads((ROOT / f"prod-hostlab-app-{point}/state.json").read_text())["phase"] == "cleaned"
            maintenance(binary, timed, points, settings)
    for name, (old, new) in samples.items():
        print(name, *(round(statistics.median(values), 4) for values in (old, new)))


if __name__ == "__main__":
    main()
