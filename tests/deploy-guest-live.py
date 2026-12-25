#!/usr/bin/env python3
"""Run only on the disposable nested host; uses real Incus/ZFS and synthetic GitHub."""
import hashlib
import io
import json
import upgrade_fixture
import os
import re
from pathlib import Path
import shutil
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


def concurrent_catalog(work, executable, data, files, revision, kinds, incus, locked):
    """Run on the synthetic host only. Use real Incus, ZFS and unprivileged transfers."""
    import time
    import pty

    items = []
    for i, kind in enumerate(kinds, 10):
        payload = {name: path.read_bytes() for name, path in files.items() if name != "SHA256SUMS"}
        payload["release.txt"] = re.sub(rb"(?m)^guest=.*$", f"guest={kind}".encode(), payload["release.txt"])
        # Each service must have a distinct Incus fingerprint.
        with tarfile.open(work / f"root-{i}", "w:xz") as tar:
            entry = tarfile.TarInfo("./fixture")
            entry.size = len(kind)
            tar.addfile(entry, io.BytesIO(kind.encode()))
        payload["rootfs.tar.xz"] = (work / f"root-{i}").read_bytes()
        manifest = "".join(f"{hashlib.sha256(body).hexdigest()}  {name}\n" for name, body in payload.items())
        payload["SHA256SUMS"] = manifest.encode()
        (work / f"sums-{i}").write_text(manifest)
        path = work / f"{i}.zip"
        with zipfile.ZipFile(path, "w") as archive:
            for name, body in payload.items():
                archive.writestr(name, body)
        items.append(dict(id=i, name=f"{kind}-1.0.0-{revision[:8]}-attested", expired=False,
                          digest="sha256:" + digest(path), size_in_bytes=path.stat().st_size,
                          workflow_run=data["artifacts"]["artifacts"][0]["workflow_run"]))
    data["artifacts"] = dict(total_count=len(items), artifacts=items)
    (work / "responses.json").write_text(json.dumps(data))
    (work / "interrupt").unlink()
    log = work / "home" / "activity"
    hold = work / "stall"
    hold.touch()
    command = [executable, "sync", "prod"]
    before = sorted(Path("/var/tmp").glob("deploy-guest-*"))
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as proc:
        try:
            for _ in range(300):
                if log.exists() and log.read_text().count("download start") == 4:
                    break
                assert proc.poll() is None, proc.stdout.read()
                time.sleep(.1)
            else:
                raise AssertionError("four downloads did not overlap")
            # The lifecycle lock must still be available during preparation.
            locked("true")
            assert "owns the artifact cache" in run(*command, good=False)
        finally:
            proc.terminate()
            output = proc.communicate(timeout=10)[0]
    assert proc.returncode and b"cancelled" in output, output
    assert before == sorted(Path("/var/tmp").glob("deploy-guest-*"))
    hold.unlink()
    log.unlink()
    (work / "deny-attestation").touch()
    failed = run(*command, good=False)
    assert "Images published 0/4" in failed and failed.count("attestation verification failed") == 1, failed
    assert not any(i["properties"].get("user.service.kind") in kinds
                   for i in json.loads(incus("image", "list", "--format=json")))
    # A rejected peer blocks publication, but the other three downloads
    # should have passed verification. Start the measured run with a cold cache.
    cache = Path("/var/cache/incus-backup/deploy-artifacts")
    for item in items[1:]:
        (cache / (item["digest"][7:] + ".zip")).unlink()
    (work / "deny-attestation").unlink()
    log.unlink()
    master, slave = pty.openpty()
    try:
        with subprocess.Popen(command, stdout=slave, stderr=slave) as proc:
            os.close(slave)
            output = bytearray()
            while True:
                try:
                    block = os.read(master, 8192)
                except OSError as e:
                    if e.errno != 5:
                        raise
                    break
                if not block:
                    break
                output.extend(block)
            assert proc.wait() == 0, output
    finally:
        os.close(master)
    assert b"RECEIVED MB" in output and b"Images published 4/4" in output, output
    assert output.count(b"fetching source revision") == 1, output
    events = log.read_text().splitlines()
    assert events.count("run") == events.count("artifacts") == 1, events
    for stage, expected in (("download", 4), ("verify", 2)):
        active = peak = 0
        for event in events:
            active += (event == stage + " start") - (event == stage + " end")
            peak = max(peak, active)
        assert active == 0 and peak == expected, events
        print(f"PASS {stage} peak {peak}")
    assert not run(*command).strip()
    for item, kind in zip(items, kinds):
        endpoint = f"/1.0/images/aliases/{kind}-latest?project=prod"
        image = json.loads(incus("query", endpoint))["target"]
        assert incus("image", "get-property", image, "user.service.attested").strip() == revision
        locked("incus", "--force-local", "--project", "prod", "image", "delete", image)
        (Path("/var/cache/incus-backup/deploy-artifacts") / (item["digest"][7:] + ".zip")).unlink()
    assert before == sorted(Path("/var/tmp").glob("deploy-guest-*"))
    print("PASS cancellation, concurrent cache exclusion, shared metadata, dashboard and batch retry")


def main():
    assert Path("/etc/incus-backup-synthetic-host-lab").is_file(), "disposable host only"
    catalog_only = sys.argv[1] == "--catalog-only"
    if catalog_only:
        package, definition = map(Path, sys.argv[2:])
    else:
        package, rootfs, metadata, definition = map(Path, sys.argv[1:])
    kind = definition.parent.name
    roles = ["persist"] + (["persist-data"] if "persist-data" in definition.read_text() else [])
    project = "prod" if catalog_only else os.environ.get("SERVICE_DEPLOY_TEST_PROJECT", "test")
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
    template = Path("/run/systemd/system/backup-guests-service@.service")
    if catalog_only:
        # Two small, unbootable images exercise real Incus catalog updates.
        rootfs, metadata = work / "rootfs.tar.xz", work / "old.tar.xz"
        for path, name, contents in [
            (metadata, "./metadata.yaml", b"architecture: x86_64\ncreation_date: 1\n"),
            (rootfs, "./fixture", work.name.encode()),
        ]:
            with tarfile.open(path, "w:xz") as tar:
                member = tarfile.TarInfo(name)
                member.size = len(contents)
                tar.addfile(member, io.BytesIO(contents))
    elif project == "prod":
        assert not template.exists()
        unit = run("systemctl", "cat", "backup-guests.service")
        assert "BORG_REPO=ssh://borg@10.78.0.3/./repo" in unit, "synthetic Borg only"
        backup = next(Path(p) for p in references if Path(p).name.endswith("-backup-guests-0.1.0"))
        unit, count = re.subn(r"(?m)^ExecStart=.*?/bin/backup-guests run --yes(?: --wait)?$", f"ExecStart={backup}/bin/backup-guests run %i --yes --wait", unit)
        assert count == 1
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
    guest_dir = repo / "guests" / kind
    guest_dir.mkdir(parents=True)
    guest_spec = definition.read_text()
    for field, size in {"root_size": "8GiB", "size": "1GiB", "memory": "2GiB"}.items():
        guest_spec = re.sub(rf'\b{field}\s*=\s*"[^"]+";', f'{field} = "{size}";', guest_spec)
    (guest_dir / "deployment.nix").write_text(guest_spec)
    (guest_dir / "VERSION").write_text("1.0.0\n")
    kinds = ["sync-a", "sync-b", "sync-c", "sync-d"]
    if catalog_only:
        for extra in kinds:
            shutil.copytree(guest_dir, repo / "guests" / extra)
    run("git", "init", repo)
    run("git", "-C", repo, "add", ".")
    run("git", "-C", repo, "-c", "commit.gpgsign=false", "-c", "user.name=Synthetic fixture",
        "-c", "user.email=fixture@invalid", "commit", "-m", "Synthetic service definition")
    revision = run("git", "-C", repo, "rev-parse", "HEAD").strip()
    commits = upgrade_fixture.revisions(run, repo, guest_dir)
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
        "release.txt": f"guest={kind}\nversion=1.0.0\nproject=runtime\npayload=rootfs.tar.xz\nmetadata=metadata.tar.xz\n",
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
        "artifacts": {"total_count": 1, "artifacts": [{"name": f"{kind}-1.0.0-{revision[:8]}-attested", "id": 1,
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
import time
parallel = len(data["artifacts"]["artifacts"]) == 4
def log(event):
    if parallel:
        with (root / "home" / "activity").open("a") as stream:
            print(event, file=stream)
if sys.argv[1:3] == ["attestation", "verify"]:
    log("verify start")
    if parallel:
        assert Path(sys.argv[3]).read_bytes() in [p.read_bytes() for p in root.glob("sums-*")]
        time.sleep(.5)
    else:
        assert Path(sys.argv[3]).read_bytes() == (root / "SHA256SUMS").read_bytes()
    log("verify end")
    assert sys.argv[sys.argv.index("--source-digest")+1] == data["run"]["head_sha"]
    assert sys.argv[sys.argv.index("--signer-workflow")+1] == "synthetic/fixture/.github/workflows/build-guest.yml"
    if (root / "deny-attestation").exists() and (
        not parallel or Path(sys.argv[3]).read_bytes() == (root / "sums-10").read_bytes()
    ):
        sys.exit(1)
    print(json.dumps([dict(verificationResult=dict(signature=dict(certificate=dict(
        runInvocationURI="https://github.com/synthetic/fixture/actions/runs/1/attempts/1"))))]))
elif endpoint.endswith("/releases/assets/42"):
    assert "Accept: application/octet-stream" in sys.argv
    sys.stdout.buffer.write((root / "hidden.zip").read_bytes())
elif "/releases?" in endpoint:
    print(json.dumps(data.get("releases", [])))
elif endpoint.endswith("/zip"):
    if (root / "interrupt").exists():
        attempts = root / "home" / "attempts"
        count = int(attempts.read_text()) + 1 if attempts.exists() else 1
        attempts.write_text(str(count))
        if count == 1:
            sys.stdout.buffer.write(b"partial zip")
            sys.exit("unexpected EOF")
    log("download start")
    if parallel:
        time.sleep(60 if (root / "stall").exists() else .8)
    archive = endpoint.split("/")[-2] + ".zip" if parallel else "artifact.zip"
    with (root / archive).open("rb") as f:
        import shutil
        shutil.copyfileobj(f, sys.stdout.buffer)
    log("download end")
elif "artifacts?" in endpoint:
    if "/runs/" in endpoint:
        log("artifacts")
    print(json.dumps(data["artifacts"]))
else:
    log("run")
    if endpoint.endswith("/2"): data["run"]["head_branch"] = "feature"
    print(json.dumps(data["run"]))
''')
    helper.chmod(0o755)
    config.write_text(json.dumps({"repository": "synthetic/fixture", "checkout": str(repo), "fetch_user": account}))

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
        assert any("deploy-guest" in item for item in record["command"])
        run("backup-guests", "resolve-lifecycle", record["id"])

    def paperless_smoke(mode):
        if kind != "paperless":
            return
        python = os.environ["SERVICE_DEPLOY_SMOKE_PYTHON"]
        assert python.startswith("/nix/store/") and python.endswith("/bin/python")
        script = definition.parent.parent.parent / "tests/paperless-smoke.py"
        incus("file", "push", script, "deploy-fixture/root/paperless-smoke.py")
        incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/touch", "/run/paperless-disposable-test")
        if project == "prod":
            # main() already verified /etc/incus-backup-synthetic-host-lab.
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/touch", "/run/paperless-synthetic-hostlab")
        print(incus("exec", "deploy-fixture", "--", python, "/root/paperless-smoke.py", mode), flush=True)

    try:
        before = sorted(p.name for p in Path("/var/tmp").glob("deploy-guest-*"))
        images_before = {v["fingerprint"] for v in json.loads(incus("image", "list", "--format", "json"))}
        run(executable, "import", project, "2", good=False)
        assert images_before == {v["fingerprint"] for v in json.loads(incus("image", "list", "--format", "json"))}
        assert not journal.exists(), "failed import preparation must leave no marker"
        if project == "prod":
            # This fixture is confined to the synthetic host lab. Exercise
            # discovery and selection among unrelated CI artifacts.
            data["run"].update(event="push", path=".github/workflows/ci.yml")
            data["artifacts"]["artifacts"][0]["workflow_run"] = {
                "id": 1, "head_branch": "main", "head_sha": revision,
            }
            data["artifacts"]["artifacts"].append({"name": "ci-timings-plan-1", "expired": False})
            data["artifacts"]["total_count"] = 2
            if catalog_only:
                data["artifacts"]["artifacts"][0]["size_in_bytes"] = artifact.stat().st_size
            (work / "responses.json").write_text(json.dumps(data))
            if catalog_only:
                alias = f"{kind}-latest"
                endpoint = f"/1.0/images/aliases/{alias}?project=prod"
                locked("incus", "--force-local", "--project", "prod", "image", "import",
                       metadata, rootfs, "--alias", alias, "user.service.version=0.9.0",
                       f"user.service.kind={kind}", "user.service.repository=synthetic/fixture")
                old = json.loads(incus("query", endpoint))["target"]
                assert old not in images_before
                # A real outstanding marker must block sync before even contacting GH.
                run("backup-guests", "with-lock", "--", executable, "invalid", good=False)
                marker = journal.read_bytes()
                responses = work / "responses.json"
                responses.rename(work / "hidden")
                blocked = run(executable, "sync", "prod", good=False)
                assert json.loads(marker)["id"] in blocked and journal.read_bytes() == marker, blocked
                (work / "hidden").rename(responses)
                resolve()
                # Fail only the alias update after a successful import. Retry
                # must repair it without manual lifecycle reconciliation.
                real = shutil.which("incus")
                shim = fake / "incus"
                shim.write_text(f'''#!{sys.executable}
import os, sys
if "query" in sys.argv and "PUT" in sys.argv:
    sys.exit("synthetic alias failure")
os.execv({real!r}, sys.argv)
''')
                shim.chmod(0o755)
                (work / "interrupt").touch()
                attempts = work / "home" / "attempts"
                checksum = digest(artifact)
                cache = Path("/var/cache/incus-backup/deploy-artifacts") / f"{checksum}.zip"
                assert not cache.exists()
                failure = run(executable, "sync", "prod", good=False)
                assert "Retry 2/3" in failure and "MB/s" in failure, failure
                assert attempts.read_text() == "2" and digest(cache) == checksum
                assert "synthetic alias failure" in failure and "sync stopped" in failure, failure
                # A same-size cache edit must trigger a fresh download before publication.
                with cache.open("r+b") as f:
                    f.write(b"bad")
                failure = run(executable, "sync", "prod", good=False)
                assert "Cached artifact failed validation" in failure, failure
                assert attempts.read_text() == "3" and digest(cache) == checksum
                artifact.rename(work / "hidden.zip")
                assert "synthetic alias failure" in failure and "sync stopped" in failure, failure
                shim.unlink()
                (work / "deny-attestation").touch()
                failure = run(executable, "sync", "prod", good=False)
                assert "attestation verification failed" in failure, failure
                (work / "deny-attestation").unlink()
                assert not journal.exists() and json.loads(incus("query", endpoint))["target"] == old
                rows = json.loads(incus("image", "list", "--format=json"))
                [partial] = [i for i in rows if i["fingerprint"] not in images_before | {old}]
                assert "user.service.artifact-1" not in partial["properties"]
            result = run(executable, "sync", "prod")
            assert not run(executable, "sync", "prod").strip()
            if catalog_only:
                assert "Reused verified artifact 1 from cache" in result, result
                assert attempts.read_text() == "3"
                cache.unlink()
                target = json.loads(incus("query", endpoint))["target"]
                assert target == partial["fingerprint"] and not journal.exists(), result
                assert incus("image", "get-property", target, "user.service.artifact-1").strip() == "verified"
                assert incus("image", "get-property", target, "user.service.attested").strip() == revision
                for image in [old, target]:
                    locked("incus", "--force-local", "--project", project, "image", "delete", image)
                # GitHub has expired the Actions ZIP. Reject incomplete mirrors and
                # require exactly the original attestation before publication.
                catalog = json.loads(Path("/var/lib/incus-backup/releases.json").read_text())
                assert catalog["guests"][kind] == dict(version="1.0.0", revision=revision, run_id=1)
                first = data["artifacts"]["artifacts"][0]
                first["expired"] = True
                manifest = dict(revision=revision, run_id=1, artifact_id=1, digest=checksum,
                                size=first["size_in_bytes"], checksums=digest(sums))
                mirror = dict(tag_name=f"guest-{kind}-1.0.0", target_commitish=revision, draft=False,
                              prerelease=False, body=json.dumps(manifest), assets=[])
                data["releases"] = [mirror]
                responses.write_text(json.dumps(data))
                assert "part count" in run(executable, "sync", "prod", good=False)
                mirror["assets"].append(dict(id=42, state="uploaded", size=manifest["size"], name="guest.zip.0000"))
                responses.write_text(json.dumps(data))
                (work / "deny-attestation").touch()
                assert "attestation verification failed" in run(executable, "sync", "prod", good=False)
                (work / "deny-attestation").unlink()
                run(executable, "import", "prod", "1", kind)
                assert json.loads(incus("query", endpoint))["target"] == target
                assert not run(executable, "sync", "prod").strip()
                locked("incus", "--force-local", "--project", project, "image", "delete", target)
                del data["releases"]
                concurrent_catalog(work, executable, data, files, revision, kinds, incus, locked)
                run("userdel", account)
                shutil.rmtree(work)
                print("PASS: sync preflight, transfer retry and speed, cache repair and reuse, failed publication isolation, alias repair and idempotent retry")
                return
        else:
            result = run(executable, "import", project, "1")
        alias = f"{kind}-latest"
        assert alias in result.splitlines(), result
        assert alias in run(executable, "import", project, "1", kind).splitlines()
        fingerprint = json.loads(run("incus", "--force-local", "query",
                                     f"/1.0/images/aliases/{alias}?project={project}"))["target"]
        assert re.fullmatch(r"[0-9a-f]{64}", fingerprint), fingerprint
        assert incus("image", "get-property", fingerprint, "user.service.version").strip() == "1.0.0"
        # Unknown and remote-qualified aliases must fail before provisioning.
        for invalid in ["missing-fixture-alias", f"local:{alias}"]:
            run(executable, "create", project, "deploy-fixture", invalid, good=False)
            assert not journal.exists()
            assert not any(v["name"] == "deploy-fixture" for v in json.loads(incus("list", "--format", "json")))
        description = incus("image", "get-property", fingerprint, "description").strip()
        assert description == f"{kind}-1.0.0-{revision[:8]}", description
        assert before == sorted(p.name for p in Path("/var/tmp").glob("deploy-guest-*"))
        print("PASS: main-only artifact validation, short Incus alias, invalid alias refusal and temporary cleanup", flush=True)
        run(executable, "create", project, "deploy-fixture", alias)
        assert not journal.exists()
        credentials = ["codex", "github", "tailscale"] if kind == "t3code" else ["tailscale"]
        for credential in credentials:
            status = run("incus", "--force-local", "--project", project, "exec", "deploy-fixture", "--",
                         "/run/current-system/sw/bin/enroll-service", "status", credential, good=False)
            assert "invalid state directory" not in status, status
            assert f"{credential}: not enrolled" in status, status
        if kind == "t3code":
            status = run("incus", "--force-local", "--project", project, "exec", "deploy-fixture", "--",
                         "/run/current-system/sw/bin/enroll-service", "status", "incus-test", good=False)
            assert "Tailscale is not online" in status, status
        incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/touch", "/root/root-only", "/persist/retained")
        for role in roles:
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/touch", f"/{role}/retained")
        print("PASS: locked creation, marker initialization and application health", flush=True)
        if kind == "paperless":
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/cp", "/persist-data/.incus-service-volume", "/run/expected-volume-marker")
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/sh", "-c", "printf 'test:wrong:persist-data:wrong-persist-data\\n' > /persist-data/.incus-service-volume")
            run("incus", "--force-local", "--project", project, "exec", "deploy-fixture", "--", "/run/current-system/sw/bin/systemctl", "restart", "paperless-consumer", good=False)
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/cp", "/run/expected-volume-marker", "/persist-data/.incus-service-volume")
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/systemctl", "reset-failed")
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/systemctl", "start", "incus-guest-persistence")
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/systemctl", "start", "paperless-consumer")
            print("PASS: incorrect secondary volume marker blocks document processing", flush=True)
        paperless_smoke("seed")
        def mutate(*args):
            return locked("incus", "--force-local", "--project", project, *args)
        next_image, later = upgrade_fixture.images(mutate, incus, work, metadata, rootfs, kind, commits)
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
        paperless_smoke("verify")
        for role in roles:
            incus("exec", "deploy-fixture", "--", "/run/current-system/sw/bin/test", "-f", f"/{role}/retained")
        run("incus", "--force-local", "--project", project, "exec", "deploy-fixture", "--", "/run/current-system/sw/bin/test", "-e", "/root/root-only", good=False)
        current = json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))
        point = current["config"]["user.service.recovery-point"]
        snapshot = json.loads(incus("query", f"/1.0/storage-pools/fast/volumes/custom/deploy-fixture-persist/snapshots/{point}?project={project}"))
        assert fingerprint in snapshot["description"]
        for role in roles:
            snapshot = json.loads(incus("query", f"/1.0/storage-pools/fast/volumes/custom/deploy-fixture-{role}/snapshots/{point}?project={project}"))
            assert fingerprint in snapshot["description"]
            assert snapshot["expires_at"] == "0001-01-01T00:00:00Z"
        assert current["config"]["user.service.revision"] == commits[0]
        assert current["config"]["volatile.base_image"] == next_image
        assert not journal.exists()
        if project == "prod":
            backup_point = current["config"]["user.service.backup-point"]
            record = json.loads((Path("/var/lib/incus-backup/journals") / f"prod-deploy-fixture-{backup_point}" / "state.json").read_text())
            assert record["phase"] == "cleaned"
            assert record["instance_id"] == current["config"]["volatile.uuid"]
            assert other_backups == set(Path("/var/lib/incus-backup/journals").glob("prod-hostlab-*/state.json"))
            (work / "skip-backup").touch()
            run(executable, "upgrade", project, "deploy-fixture", later, good=False)
            (work / "skip-backup").unlink()
            assert not journal.exists()
            assert json.loads(incus("query", f"/1.0/instances/deploy-fixture?project={project}"))["status"] == "Running"
            print("PASS: automatic targeted Borg backup; failed backup and stale success both block rotation", flush=True)
        print("PASS: invalid identity refused while running; root rotation preserves persistence and paired recovery metadata", flush=True)
        for args in [("stop", "deploy-fixture", "--timeout", "120"), ("delete", "deploy-fixture"),
                     *[("storage", "volume", "delete", "fast", f"deploy-fixture-{role}") for role in roles], ("image", "delete", fingerprint), ("image", "delete", next_image), ("image", "delete", later)]:
            locked("incus", "--force-local", "--project", project, *args)
    finally:
        config.unlink()
        if project == "prod" and not catalog_only:
            template.unlink()
            run("/run/current-system/sw/bin/systemctl", "daemon-reload")
        # Failed fixtures intentionally remain available for inspection.
    run("userdel", account)
    shutil.rmtree(work)


if __name__ == "__main__":
    main()
