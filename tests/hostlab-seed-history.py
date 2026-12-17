#!/usr/bin/env python3
"""Populate a separate encrypted scale fixture from an existing synthetic capture."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile

repo = "ssh://borg@10.78.0.3/./repo"
if (not Path("/etc/incus-backup-synthetic-host-lab").is_file()
        or socket.gethostname().split(".")[0] != "backup-guests-lab"
        or any(k.startswith("BORG_") for k in os.environ)):
    sys.exit("requires the disposable backup lab")
config = json.loads(Path("/etc/backup-guests-environment.json").read_text())
if config["BORG_REPO"] != repo or "/root/borg-backup-key" not in config["BORG_RSH"]:
    sys.exit("unexpected lab credentials")
parser = argparse.ArgumentParser()
parser.add_argument("runner")
parser.add_argument("--creator", default="borg", help="packaged Borg create adapter or plain borg")
mode = parser.add_mutually_exclusive_group()
mode.add_argument("--images", action="store_true", help="16 synthetic image identities and 256 points")
mode.add_argument("--dense", action="store_true", help="8 points with 30,000 extra files each")
options = parser.parse_args()
source = json.loads(subprocess.check_output(
    [options.runner, "history", "hostlab-app", "--json"]))[0]
env = dict(os.environ, **{k: v for k, v in config.items() if v})
target = repo + ("-dense" if options.dense else "-images" if options.images else "-scale")
full = dict(env, BORG_RSH=env["BORG_RSH"].replace("/root/borg-backup-key", "/root/borg-hostlab-key"))
subprocess.run(["borg", "init", "--encryption=repokey", target], env=full, check=True)
with tempfile.TemporaryDirectory() as tmp:
    def borg(*args):
        program = options.creator if args[0] == "create" and "manifest.json" in args else "borg"
        subprocess.run([program, *args], cwd=tmp, env=env, check=True)

    if not options.images:
        image = source["manifest"]["recovery_metadata"]["image_archive"]
        borg("extract", repo + "::" + image)
        borg("create", target + "::" + image, "image.json", *json.loads(Path(tmp, "image.json").read_text())["files"])
    borg("extract", "--numeric-ids", repo + "::" + source["archive"])
    if options.dense:
        tree = Path(tmp, "volumes/persist/dense")
        tree.mkdir()
        for i in range(30000):
            (tree / str(i)).touch()
    for index in range(1 if options.dense else 16):
        service = f"scale-{index:02}"
        if options.images:
            # Tiny synthetic artifacts isolate metadata latency from bulk transfer.
            payload = f"fixture-{index}".encode()
            fingerprint = hashlib.sha256(payload).hexdigest()
            image = "incus-image--sha256-" + fingerprint
            Path(tmp, "image").write_bytes(payload)
            Path(tmp, "image.json").write_text(json.dumps(dict(
                schema_version=1, fingerprint=fingerprint, instance_type="container",
                properties={}, files=["image"])))
            borg("create", target + "::" + image, "image.json", "image")
        for version in range(8 if options.dense else 16 if options.images else 12):
            if options.dense:
                tree = tree.rename(tree.with_name(f"tree{version}"))
            point = f"backup-guests-scale-{version:03}"
            manifest = json.loads(json.dumps(source["manifest"]).replace("hostlab-app", service))
            if options.images:
                manifest["recovery_metadata"].update(root_image=fingerprint, image_archive=image)
            manifest["recovery_point"] = point
            for v in manifest["volumes"]:
                v["snapshot"] = point
            Path(tmp, "manifest.json").write_text(json.dumps(manifest))
            borg("create", "--timestamp", f"2025-01-{version + 1:02}T00:00:00",
                 f"{target}::backup-guests-lab--prod--{service}--{point}",
                 "manifest.json", "config", "volumes/persist", "volumes/persist-data")
        print(service, flush=True)
    borg("check", "--verify-data", target)
