#!/usr/bin/env python3
"""Run only on the disposable nested host; uses real Incus/ZFS and synthetic GitHub."""
import hashlib
from contextlib import closing
import io
import json
import upgrade_fixture
import os
import re
import pty
import select
import time
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import zipfile


def run(*args, good=True, **kwargs):
    result = subprocess.run([str(a) for a in args], text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, **kwargs)
    if (result.returncode == 0) != good:
        raise RuntimeError(f"{args}: {result.stdout}")
    return result.stdout


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def main():
    assert Path("/etc/incus-backup-synthetic-host-lab").is_file(), "disposable host only"
    package, rootfs, metadata, definition = map(Path, sys.argv[1:])
    assert (package / "bin/deploy-guest").is_file()
    assert all(path.is_file() for path in (rootfs, metadata, definition)), "missing fixture input"
    project = os.environ.get("SERVICE_DEPLOY_TEST_PROJECT", "test")
    assert project in ("prod", "test")
    config = Path("/etc/deploy-guest.json")
    journal = Path("/var/lib/incus-backup/journals/.lifecycle")
    assert not config.exists() and not config.is_symlink() and not journal.exists(), "existing deployment state must be inspected"
    work = Path(tempfile.mkdtemp(prefix="deploy-live-", dir="/var/tmp"))
    work.chmod(0o755)
    fake = work / "bin"
    fake.mkdir()
    references = run("nix-store", "-q", "--references", package).splitlines()
    tools = [str(Path(p) / "bin") for p in references if (Path(p) / "bin").is_dir()]
    os.environ["PATH"] = ":".join([str(fake), *tools, "/run/current-system/sw/bin", "/bin"])
    executable = package / "bin/.deploy-guest-wrapped"
    restore = next(Path(p) / "bin/.backup-guests-wrapped" for p in references
                   if Path(p).name.endswith("-backup-guests-0.1.0"))
    # Preserve the Incus fault shim through the real lifecycle supervisor.
    (fake / "backup-guests").symlink_to(restore)
    template = Path("/run/systemd/system/backup-guests-service@.service")
    if project == "prod":
        assert not template.exists()
        unit = run("systemctl", "cat", "backup-guests.service")
        assert "BORG_REPO=ssh://borg@10.78.0.3/./repo" in unit, "synthetic Borg only"
        backup = next(Path(p) for p in references if Path(p).name.endswith("-backup-guests-0.1.0"))
        # Runtime drop-ins may replace ExecStart. Build one current template
        # while retaining the synthetic unit's credential/environment settings.
        unit, count = re.subn(r"(?m)^ExecStart=.*\n", "", unit)
        assert count >= 1
        unit += f"\n[Service]\nExecStart={backup}/bin/backup-guests run %i --yes --wait\n"
        template.write_text(unit)
        run("systemctl", "daemon-reload")
        systemctl = fake / "systemctl"
        systemctl.write_text(f'''#!{sys.executable}
import os, sys
from pathlib import Path
root = Path({str(work)!r})
if sys.argv[1] == "start":
    if (root / "fail-backup").exists(): sys.exit(1)
    if (root / "skip-backup").exists(): sys.exit(0)
os.execv("/run/current-system/sw/bin/systemctl", ["systemctl", *sys.argv[1:]])
''')
        systemctl.chmod(0o755)
    account = "deploy-fixture"
    run("useradd", "--system", "--home-dir", work / "home", account)
    repo = work / "repo"
    repo.mkdir()
    (work / "home").mkdir()
    guest_dir = repo / "guests/deploy-fixture"
    guest_dir.mkdir(parents=True)
    (guest_dir / "deployment.nix").write_text(definition.read_text())
    (guest_dir / "VERSION").write_text("1.0.0\n")
    run("git", "init", repo)
    run("git", "-C", repo, "add", ".")
    run("git", "-C", repo, "-c", "commit.gpgsign=false", "-c", "user.name=Synthetic fixture",
        "-c", "user.email=fixture@invalid", "commit", "-m", "Synthetic service definition")
    revision = run("git", "-C", repo, "rev-parse", "HEAD").strip()
    commits = upgrade_fixture.revisions(run, repo, guest_dir)
    changed_definition = definition.read_text().replace('size = "256MiB"', 'size = "384MiB"').replace('size = "512MiB"', 'size = "768MiB"').replace('persist-data = {\n      pool = "fast"', 'persist-data = {\n      pool = "bulk"')
    assert changed_definition != definition.read_text() and 'pool = "bulk"' in changed_definition
    (guest_dir / "deployment.nix").write_text(changed_definition)
    (guest_dir / "VERSION").write_text("1.1.0\n")
    run("git", "-C", repo, "add", ".")
    run("git", "-C", repo, "-c", "commit.gpgsign=false", "-c", "user.name=Synthetic fixture",
        "-c", "user.email=fixture@invalid", "commit", "-m", "Move secondary and resize both volumes")
    target_revision = run("git", "-C", repo, "rev-parse", "HEAD").strip()
    origin = work / "origin.git"
    run("git", "clone", "--bare", repo, origin)
    run("git", "-C", repo, "remote", "add", "origin", origin)
    run("chown", "-R", account, repo, origin, work / "home")
    artifact = work / "artifact.zip"
    pinned = work / "metadata.tar.xz"
    with tarfile.open(metadata) as source, tarfile.open(pinned, "w:xz") as target:
        for member in source.getmembers():
            target.addfile(member, source.extractfile(member) if member.isfile() else None)
        content = (revision + "\n").encode()
        item = tarfile.TarInfo("./service-source-revision")
        item.size = len(content)
        target.addfile(item, io.BytesIO(content))
    files = {"metadata.tar.xz": pinned, "rootfs.tar.xz": rootfs}
    for name, content in {
        "source-revision.txt": revision + "\n",
        "release.txt": "guest=deploy-fixture\nversion=1.0.0\nproject=runtime\npayload=rootfs.tar.xz\nmetadata=metadata.tar.xz\n",
        "flake.lock": "{}\n",
    }.items():
        path = work / name
        path.write_text(content)
        files[name] = path
    sums = work / "SHA256SUMS"
    sums.write_text("".join(f"{digest(path)}  {name}\n" for name, path in files.items()))
    files["SHA256SUMS"] = sums
    with zipfile.ZipFile(artifact, "w", compression=zipfile.ZIP_STORED, strict_timestamps=False) as archive:
        for name, path in files.items():
            archive.write(path, name)
    data = {
        "run": {"id": 1, "repository": {"full_name": "synthetic/fixture"},
                "head_repository": {"full_name": "synthetic/fixture"}, "status": "completed", "conclusion": "success", "head_branch": "main", "head_sha": revision,
                "path": ".github/workflows/ci.yml", "event": "push"},
        "artifacts": {"total_count": 1, "artifacts": [{"name": f"deploy-fixture-1.0.0-{revision[:8]}-attested", "id": 1,
                       "expired": False, "digest": "sha256:" + digest(artifact)}]},
    }
    (work / "responses.json").write_text(json.dumps(data))
    helper = fake / "gh"
    helper.write_text(f'''#!{sys.executable}
import json, sys
from pathlib import Path
root = Path({str(work)!r})
data = json.loads((root / "responses.json").read_text())
endpoint = sys.argv[-1]
if sys.argv[1:3] == ["attestation", "verify"]:
    assert Path(sys.argv[3]).read_bytes() == (root / "SHA256SUMS").read_bytes()
    assert sys.argv[sys.argv.index("--source-digest")+1] == data["run"]["head_sha"]
    assert sys.argv[sys.argv.index("--signer-workflow")+1] == "synthetic/fixture/.github/workflows/build-guest.yml"
    if (root / "deny-attestation").exists():
        sys.exit(1)
    print(json.dumps([dict(verificationResult=dict(signature=dict(certificate=dict(
        runInvocationURI="https://github.com/synthetic/fixture/actions/runs/1/attempts/1"))))]))
elif "/releases?" in endpoint:
    print(json.dumps(data.get("releases", [])))
elif endpoint.endswith("/zip"):
    with (root / "artifact.zip").open("rb") as f:
        import shutil
        shutil.copyfileobj(f, sys.stdout.buffer)
elif "artifacts?" in endpoint:
    print(json.dumps(data["artifacts"]))
else:
    if endpoint.endswith("/2"): data["run"]["head_branch"] = "feature"
    print(json.dumps(data["run"]))
''')
    helper.chmod(0o755)
    config.write_text(json.dumps({"repository": "synthetic/fixture", "checkout": str(repo), "fetch_user": account}))
    real_incus = shutil.which("incus")
    wrapper = fake / "incus"
    wrapper.write_text(f'''#!{sys.executable}
import subprocess, sys
from pathlib import Path
root = Path({str(work)!r})
args = sys.argv[1:]
result = subprocess.run([{real_incus!r}, *args])
if result.returncode == 0 and (root / "corrupt-copy").exists() and args[-1] == "bulk/deploy-fixture-persist-data" and "copy" in args:
    target = root / "corruption-mount"
    target.mkdir(exist_ok=True)
    subprocess.run(["mount", "-t", "zfs", "bulk/custom/{project}_deploy-fixture-persist-data", str(target)], check=True)
    try:
        (target / "corrupted-in-transit").write_text("synthetic corruption")
    finally:
        subprocess.run(["umount", str(target)], check=True)
sys.exit(result.returncode)
''')
    wrapper.chmod(0o755)

    def incus(*args):
        if args[0] == "query":
            return run("incus", "--force-local", *args)
        return run("incus", "--force-local", "--project", project, *args)

    def locked(*args):
        return run("backup-guests", "with-lock", "--", *args)

    def resolve():
        if not journal.exists():
            return
        record = json.loads(journal.read_text())
        assert any("deploy-guest" in item or "backup-guests" in item for item in record["command"])
        run("backup-guests", "resolve-lifecycle", record["id"])

    def terminal(action, target, answer, good=True):
        master, slave = pty.openpty()
        child = subprocess.Popen([str(restore if action == "restore" else executable), action, project, "deploy-fixture", target],
                                 stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        output = b""
        sent = False
        deadline = time.monotonic() + 300
        try:
            while time.monotonic() < deadline:
                if select.select([master], [], [], 0.1)[0]:
                    try:
                        chunk = os.read(master, 65536)
                    except OSError:
                        break
                    if not chunk:
                        break
                    output += chunk
                    if b"[y/N]" in output and not sent:
                        assert b"Pool capacity" in output and b"fast:" in output and b"bulk:" in output, output.decode()
                        required = re.search(rb"bulk: available [^\n]+required free [^(]+\((\d+) bytes\)", output)
                        assert required and int(required[1]) < 768 * 1024**2, output.decode()
                        if action == "restore":
                            assert b"DATA-LOSS WARNING" in output and target.encode() in output
                        os.write(master, answer.encode() + b"\n")
                        sent = True
                if child.poll() is not None:
                    break
            assert sent and output.count(b"[y/N]") == 1, output.decode()
            assert (child.wait(timeout=5) == 0) == good, output.decode()
            return output.decode()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            os.close(master)

    def transient_cleanup():
        assert before == sorted(p.name for p in Path("/var/tmp").glob("deploy-guest-*"))
        mounts = run("findmnt", "-rn", "-o", "SOURCE,TARGET")
        assert not any(" /var/tmp/deploy-guest-" in line or f" {work}/" in line
                       for line in mounts.splitlines()), mounts

    try:
        before = sorted(p.name for p in Path("/var/tmp").glob("deploy-guest-*"))
        images_before = {v["fingerprint"] for v in json.loads(incus("image", "list", "--format", "json"))}
        run(executable, "import", project, "2", good=False)
        assert images_before == {v["fingerprint"] for v in json.loads(incus("image", "list", "--format", "json"))}
        resolve()  # Failure was before any import and the inspected image set is unchanged.
        result = run(executable, "import", project, "1")
        alias = result.strip().splitlines()[-1]
        fingerprint = json.loads(incus("query", f"/1.0/images/aliases/{alias}?project={project}"))["target"]
        assert len(fingerprint) == 64, result
        assert incus("image", "get-property", fingerprint, "user.service.attested").strip() == revision
        assert before == sorted(p.name for p in Path("/var/tmp").glob("deploy-guest-*"))
        print("PASS: main-only artifact validation, checksum verification, import and temporary cleanup", flush=True)
        run(executable, "create", project, "deploy-fixture", fingerprint)
        assert not journal.exists()
        identity = json.loads(incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/guest-state", "identity"))
        assert identity == {"project": project, "name": "deploy-fixture"}
        for role in ("persist", "persist-data"):
            marker = incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/cat", f"/{role}/.incus-service-volume").strip()
            assert marker == f"{project}:deploy-fixture:{role}:deploy-fixture-{role}"
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/sqlite3", f"/{role}/records.sqlite", "CREATE TABLE records(value TEXT); INSERT INTO records VALUES ('before');")
        incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/touch", "/root/root-only", "/persist/retained", "/persist-data/retained")
        print("PASS: locked creation initializes both markers and validates application health", flush=True)
        def mutate(*args):
            return locked("incus", "--force-local", "--project", project, *args)
        next_image, later = upgrade_fixture.images(mutate, incus, work, metadata, rootfs, "deploy-fixture", commits)
        # Wrong declared project is refused before shutdown/snapshot.
        locked("incus", "--force-local", "--project", project, "config", "set", "deploy-fixture", "user.service.project=default")
        run(executable, "upgrade", project, "deploy-fixture", next_image, good=False)
        current = json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))
        assert current["status"] == "Running"
        assert json.loads(incus("query", f"/1.0/storage-pools/fast/volumes/custom/deploy-fixture-persist/snapshots?project={project}")) == []
        resolve()
        locked("incus", "--force-local", "--project", project, "config", "set", "deploy-fixture", f"user.service.project={project}")
        other_backups = set(Path("/var/lib/incus-backup/journals").glob("prod-hostlab-*/state.json"))
        if project == "prod":
            (work / "fail-backup").touch()
            run(executable, "upgrade", project, "deploy-fixture", next_image, good=False)
            (work / "fail-backup").unlink()
            assert not journal.exists()
            assert json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))["status"] == "Running"
        run(executable, "upgrade", project, "deploy-fixture", next_image)
        incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/test", "-f", "/persist/retained")
        run("incus", "--force-local", "--project", project, "exec", "deploy-fixture", "--", "/run/current-system/sw/bin/test", "-e", "/root/root-only", good=False)
        current = json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))
        point = current["config"]["user.service.recovery-point"]
        snapshot = json.loads(incus("query", f"/1.0/storage-pools/fast/volumes/custom/deploy-fixture-persist/snapshots/{point}?project={project}"))
        recovery = json.loads(snapshot["description"])
        assert recovery["source"]["image"] == fingerprint and set(recovery["volumes"]) == {"persist", "persist-data"}
        secondary_snapshot = json.loads(incus("query", f"/1.0/storage-pools/fast/volumes/custom/deploy-fixture-persist-data/snapshots/{point}?project={project}"))
        assert snapshot["description"] == secondary_snapshot["description"]
        assert current["config"]["user.service.revision"] == commits[0]
        assert current["config"]["volatile.base_image"] == next_image
        assert not journal.exists()
        if project == "prod":
            backup_point = current["config"]["user.service.backup-point"]
            record = json.loads((Path("/var/lib/incus-backup/journals") / f"prod-deploy-fixture-{backup_point}" / "state.json").read_text())
            assert record["phase"] == "cleaned"
            assert record["instance_id"] == current["config"]["volatile.uuid"]
            assert {s["volume"] for s in record["snapshots"]} == {"deploy-fixture-persist", "deploy-fixture-persist-data"}
            assert other_backups == set(Path("/var/lib/incus-backup/journals").glob("prod-hostlab-*/state.json"))
            (work / "skip-backup").touch()
            run(executable, "upgrade", project, "deploy-fixture", later, good=False)
            (work / "skip-backup").unlink()
            assert not journal.exists()
            assert json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))["status"] == "Running"
            print("PASS: automatic targeted Borg backup; failed backup and stale success both block rotation", flush=True)
        print("PASS: invalid identity refused while running; root rotation preserves persistence and paired recovery metadata", flush=True)
        # Publish the second immutable fixture release using the same actual root.
        with tarfile.open(metadata) as source, tarfile.open(pinned, "w:xz") as target:
            for member in source.getmembers():
                target.addfile(member, source.extractfile(member) if member.isfile() else None)
            content = (target_revision + "\n").encode()
            item = tarfile.TarInfo("./service-source-revision")
            item.size = len(content)
            target.addfile(item, io.BytesIO(content))
        files["release.txt"].write_text(files["release.txt"].read_text().replace("1.0.0", "1.1.0"))
        files["source-revision.txt"].write_text(target_revision + "\n")
        sums.write_text("".join(f"{digest(path)}  {name}\n" for name, path in files.items() if name != "SHA256SUMS"))
        with zipfile.ZipFile(artifact, "w", compression=zipfile.ZIP_STORED, strict_timestamps=False) as archive:
            for name, path in files.items():
                archive.write(path, name)
        data["run"]["head_sha"] = target_revision
        data["artifacts"]["artifacts"][0].update(name=f"deploy-fixture-1.1.0-{target_revision[:8]}-attested", digest="sha256:" + digest(artifact))
        (work / "responses.json").write_text(json.dumps(data))
        target_alias = run(executable, "import", project, "1").strip().splitlines()[-1]
        assert target_alias == alias == "deploy-fixture-latest"
        target_image = json.loads(incus("query", f"/1.0/images/aliases/{target_alias}?project={project}"))["target"]
        assert target_image != fingerprint
        assert json.loads(incus("query", f"/1.0/images/{fingerprint}?project={project}"))["aliases"] == []
        run(executable, "upgrade", project, "deploy-fixture", target_image, good=False)
        assert not journal.exists()
        terminal("upgrade", target_image, "no", good=False)
        assert not journal.exists()
        (work / "corrupt-copy").touch()
        failure = terminal("upgrade", target_image, "yes", good=False)
        (work / "corrupt-copy").unlink()
        assert "differ from the quiesced source" in failure, failure
        failed = json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))
        assert failed["status"] == "Stopped" and failed["expanded_devices"]["persist-data"]["pool"] == "fast"
        assert journal.exists()
        destination = json.loads(incus("query", f"/1.0/storage-pools/bulk/volumes/custom/deploy-fixture-persist-data?project={project}"))
        assert destination["used_by"] == []
        transient_cleanup()
        resolve()  # Inspected: original data remains attached, corrupt copy is unattached.
        locked("incus", "--force-local", "--project", project, "storage", "volume", "delete", "bulk", "deploy-fixture-persist-data")
        run("incus", "--force-local", "--project", project, "storage", "volume", "show", "bulk", "deploy-fixture-persist-data", good=False)
        assert not journal.exists()
        transient_cleanup()
        locked("incus", "--force-local", "--project", project, "start", "deploy-fixture")
        print("PASS: corrupted copy is refused before cutover; original attachment and durable failure marker retained", flush=True)
        terminal("upgrade", target_image, "yes")
        transient_cleanup()
        current = json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))
        storage_point = current["config"]["user.service.recovery-point"]
        assert current["expanded_devices"]["persist-data"]["pool"] == "bulk"
        assert current["config"]["user.service.revision"] == target_revision
        fast_volumes = json.loads(incus("storage", "volume", "list", "fast", "--format", "json"))
        assert not any(v["name"].startswith("deploy-fixture-persist-retained-") for v in fast_volumes), "quota growth must not retain a full primary copy"
        for role, pool in (("persist", "fast"), ("persist-data", "bulk")):
            volume = json.loads(incus("query", f"/1.0/storage-pools/{pool}/volumes/custom/deploy-fixture-{role}?project={project}"))
            expected = (384 if role == "persist" else 768) * 1024**2
            assert int(volume["config"]["size"].removesuffix("B")) == int(expected), volume
            assert incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/sqlite3", f"/{role}/records.sqlite", "SELECT value FROM records;").strip() == "before"
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/sqlite3", f"/{role}/records.sqlite", "UPDATE records SET value='after';")
        print("PASS: one-command approval/decline; fast-to-bulk move retains snapshots and resizes both volumes", flush=True)
        run(restore, "restore", project, "deploy-fixture", storage_point, good=False)
        terminal("restore", storage_point, "no", good=False)
        assert not journal.exists()
        transient_cleanup()
        locked("incus", "--force-local", "--project", project, "stop", "deploy-fixture", "--timeout", "120")
        terminal("restore", storage_point, "yes")
        current = json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))
        assert current["config"]["volatile.base_image"] == next_image
        assert current["config"]["user.service.revision"] == commits[0]
        assert current["expanded_devices"]["persist-data"]["pool"] == "fast"
        for role in ("persist", "persist-data"):
            assert incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/sqlite3", f"/{role}/records.sqlite", "PRAGMA integrity_check; SELECT value FROM records;").strip() == "ok\nbefore"
        assert not journal.exists()
        transient_cleanup()
        for pool in ("fast", "bulk"):
            assert not any(v["name"].startswith("deploy-fixture-") and "-restore-" in v["name"]
                           for v in json.loads(incus("storage", "volume", "list", pool, "--format", "json")))
        # A snapshot copied to a fresh volume does not inherit the complete
        # history: a partial/missing set must be refused without stopping.
        failure = run(restore, "restore", project, "deploy-fixture", storage_point, good=False)
        assert "not found" in failure.lower() or "complete matching" in failure, failure
        assert current["status"] == "Running" and not journal.exists()
        print("PASS: explicit paired root/data rollback restores both databases and original placement; newer volumes retained", flush=True)
        locked("incus", "--force-local", "--project", project, "stop", "deploy-fixture", "--timeout", "120")
        # Read preserved newer writes through an immutable snapshot copy only.
        for role, pool in (("persist", "fast"), ("persist-data", "bulk")):
            volumes = json.loads(incus("storage", "volume", "list", pool, "--format", "json"))
            retained = [v["name"] for v in volumes if v["name"].startswith(f"deploy-fixture-{role}-retained-")]
            assert retained, (role, pool)
            point = current["config"]["user.service.recovery-point"]
            retained_name = f"deploy-fixture-{role}-retained-{point.removeprefix('pre-rollback-')}"
            assert retained_name in retained
            mounted = work / f"retained-{role}"
            mounted.mkdir()
            run("mount", "-t", "zfs", "-o", "ro", f"{pool}/custom/{project}_{retained_name}@snapshot-{point}", mounted)
            try:
                with closing(sqlite3.connect(f"file:{mounted}/records.sqlite?mode=ro&immutable=1", uri=True)) as database:
                    assert database.execute("SELECT value FROM records").fetchall() == [("after",)]
            finally:
                run("umount", mounted)
        locked("incus", "--force-local", "--project", project, "start", "deploy-fixture")
        # Removal is one approved operation. Declining/non-TTY never stops or backs up.
        run(executable, "remove", project, "deploy-fixture", good=False)
        assert not journal.exists()
        assert json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))["status"] == "Running"
        # Holds must be refused during preflight, before deleting the guest.
        locked("incus", "--force-local", "--project", project, "storage", "volume", "snapshot", "create", "fast", "deploy-fixture-persist", "removal-protection")
        snapshots = run("zfs", "list", "-H", "-t", "snapshot", "-o", "name", "-r", f"fast/custom/{project}_deploy-fixture-persist").splitlines()
        assert snapshots
        run("zfs", "hold", "remove-protection", snapshots[0])
        refused = run(executable, "remove", project, "deploy-fixture", "--yes-data-loss", good=False)
        assert "held or deferred snapshot" in refused, refused
        run("zfs", "release", "remove-protection", snapshots[0])
        assert not journal.exists()
        if project == "prod":
            # Verify automatic configured credentials, rather than inheriting Borg env.
            environment = Path("/etc/backup-guests-environment.json")
            saved = os.readlink(environment)
            declared = json.loads(environment.read_text())
            environment.unlink()
            try:
                declared["BORG_REPO"] = "ssh://borg@10.78.0.3/./missing-removal-repository"
                environment.write_text(json.dumps(declared))
                run(executable, "remove", project, "deploy-fixture", "--yes-data-loss", good=False)
                assert not journal.exists()
                assert json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))["status"] == "Running"
            finally:
                environment.unlink()
                environment.symlink_to(saved)
        run(package / "bin/deploy-guest", "remove", project, "deploy-fixture", "--yes-data-loss")
        assert not journal.exists()
        if project == "prod":
            records = [json.loads(p.read_text()) for p in Path("/var/lib/incus-backup/journals").glob("prod-deploy-fixture-*/state.json")]
            final = max(records, key=lambda record: int(record["recovery_point"].split("-")[2]))
            assert final["phase"] == "cleaned" and final["original_status"] == "Stopped", final
        print("PASS: removal refuses non-TTY and held snapshots; final stopped backup verifies before deleting guest, both volumes and retained ZFS history", flush=True)
        for image in (fingerprint, next_image, later, target_image):
            locked("incus", "--force-local", "--project", project, "image", "delete", image)
        assert not json.loads(incus("list", "deploy-fixture", "--format", "json"))
        for pool in ("fast", "bulk"):
            assert not any(v["name"].startswith("deploy-fixture-")
                           for v in json.loads(incus("storage", "volume", "list", pool, "--format", "json")))
        assert images_before == {v["fingerprint"] for v in json.loads(incus("image", "list", "--format", "json"))}
        assert not journal.exists()
        transient_cleanup()
    finally:
        config.unlink()
        if project == "prod":
            template.unlink()
            run("/run/current-system/sw/bin/systemctl", "daemon-reload")
        # Failed fixtures intentionally remain available for inspection.
    run("userdel", account)
    shutil.rmtree(work)
    assert not work.exists() and not config.exists()
    if project == "prod":
        assert not template.exists()
    run("getent", "passwd", account, good=False)
    transient_cleanup()
    print("PASS: failure/recovery and successful cleanup leave no temporary mounts, restore volumes, fixture resources, configuration or lifecycle marker", flush=True)


if __name__ == "__main__":
    main()
