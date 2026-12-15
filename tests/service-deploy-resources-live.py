#!/usr/bin/env python3
"""Real Incus/ZFS/Borg resource rotation, only on the synthetic nested host."""
import json
import io
import os
from pathlib import Path
import pty
import re
import select
import shutil
import subprocess
import sys
import tempfile
import tarfile
import time


def run(*args, good=True, **kwargs):
    result = subprocess.run(list(map(str, args)), text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, **kwargs)
    assert (result.returncode == 0) == good, result.stdout
    return result.stdout


def main():
    assert Path("/etc/incus-backup-synthetic-host-lab").is_file()
    assert run("hostname", "-s").strip() == "incus-backup-lab"
    package, image = sys.argv[1:]
    executable = Path(package) / "bin/.service-deploy-wrapped"
    assert executable.is_file()
    # Exercise the unwrapped worker so fault shims stay on PATH, while keeping
    # the package's pinned dependencies available on a minimal lab host.
    wrapper = (Path(package) / "bin/service-deploy").read_text()
    package_path = re.search(r"export PATH='([^']+)'", wrapper)
    assert package_path, "unexpected package wrapper"
    os.environ["PATH"] = package_path[1] + ":" + os.environ["PATH"]
    project, name = "prod", "resource-fixture"
    config = Path("/etc/service-deployment.json")
    marker = Path("/var/lib/incus-backup/journals/.lifecycle")
    assert not config.exists() and not marker.exists()
    assert name not in run("incus", "list", "--project", project, "--format", "csv", "-c", "n").splitlines()
    work = Path(tempfile.mkdtemp(prefix="resource-rotation-", dir="/var/tmp"))
    work.chmod(0o755)
    account = "resource-fixture"
    run("useradd", "--system", "--home-dir", work / "home", account)
    (work / "home").mkdir()
    repo = work / "repo"
    definitions = repo / "guests/resource-fixture"
    definitions.mkdir(parents=True)
    definition = definitions / "deployment.nix"
    definition.write_text('''{
      schema = 1; instance_type = "container"; profile = "default";
      root_size = "2GiB"; volumes = { persist = { pool = "fast"; size = "2GiB"; }; persist-data = { pool = "fast"; size = "2GiB"; }; };
      nesting = false; cpu = "1"; memory = "256MiB"; health = [ [ "/bin/true" ] ];
    }''')
    run("git", "init", repo)
    run("git", "-C", repo, "add", ".")
    run("git", "-C", repo, "-c", "commit.gpgsign=false", "-c", "user.name=Fixture",
        "-c", "user.email=fixture@invalid", "commit", "-m", "Synthetic resource targets")
    revision = run("git", "-C", repo, "rev-parse", "HEAD").strip()
    origin = work / "origin.git"
    run("git", "clone", "--bare", repo, origin)
    run("git", "-C", repo, "remote", "add", "origin", origin)
    run("chown", "-R", account, repo, origin, work / "home")
    config.write_text(json.dumps({"repository": "synthetic/fixture", "checkout": str(repo),
                                  "fetch_user": account}))
    incus_binary, backup_binary = shutil.which("incus"), shutil.which("incus-backup")
    assert incus_binary and backup_binary
    shims = work / "bin"
    shims.mkdir()
    env = {**os.environ, "PATH": f"{shims}:{os.environ['PATH']}"}

    def incus(*args, **kwargs):
        return run(incus_binary, "--force-local", "--project", project, *args, **kwargs)

    def locked(*args):
        return run(backup_binary, "with-lock", "--", *args)

    def mutate(*args):
        return locked(incus_binary, "--force-local", "--project", project, *args)

    def query(path):
        return json.loads(run(incus_binary, "--force-local", "query", f"/1.0/{path}?project={project}"))

    def storage_approval():
        plan = json.loads(run(executable, "plan", project, name, image, env=env))
        return ["--approve-storage", plan["approval"]] if plan["plan"]["from"] != plan["plan"]["to"] else []

    def rotate(*flags, good=True):
        inspection = subprocess.run([str(executable), "plan", project, name, image],
                                    env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        if inspection.returncode:
            assert not good, inspection.stdout
            return inspection.stdout
        plan = json.loads(inspection.stdout)
        approval = ["--approve-storage", plan["approval"]] if plan["plan"]["from"] != plan["plan"]["to"] else []
        return run(executable, "rotate", project, name, image, *approval, *flags, env=env, good=good)

    def terminal(answer):
        master, slave = pty.openpty()
        child = subprocess.Popen([str(executable), "rotate", project, name, image, *storage_approval()],
                                 stdin=slave, stdout=slave, stderr=slave, env=env)
        os.close(slave)
        output = b""
        deadline = time.monotonic() + 300
        sent = False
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
                        os.write(master, answer.encode() + b"\n")
                        sent = True
                if child.poll() is not None:
                    break
            assert sent, output.decode()
            code = child.wait(timeout=5)
            return code, output.decode()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            os.close(master)

    def resolve():
        record = json.loads(marker.read_text())
        run(backup_binary, "resolve-lifecycle", record["id"])
        return record

    def shim(name_, body):
        path = shims / name_
        path.write_text("#!/bin/sh\nset -eu\n" + body)
        path.chmod(0o755)

    try:
        # Public image metadata has an expiry date. Repackage a separate fixture
        # image without expiry, matching the retained native service artifacts.
        incus("image", "export", image, work / "base")
        with tarfile.open(work / "base") as source, tarfile.open(work / "metadata.tar.xz", "w:xz") as target:
            for member in source.getmembers():
                content = source.extractfile(member) if member.isfile() else None
                if member.name.lstrip("./") == "metadata.yaml":
                    data = re.sub(rb"(?m)^expiry_date:.*\n", b"", content.read())
                    member.size = len(data)
                    content = io.BytesIO(data)
                target.addfile(member, content)
            data = revision.encode()
            member = tarfile.TarInfo("service-source-revision")
            member.size = len(data)
            target.addfile(member, io.BytesIO(data))
        mutate("image", "import", work / "metadata.tar.xz", work / "base.root", "--alias", "resource-fixture-image")
        image = query("images/aliases/resource-fixture-image")["target"]
        mutate("image", "set-property", image, "user.service.kind=resource-fixture",
               f"user.service.revision={revision}", "user.service.repository=synthetic/fixture")
        mutate("init", image, name, "-c", "security.privileged=false", "-c", "security.nesting=false",
               "-c", "security.guestapi=true", "-c", "user.service.project=prod",
               "-c", "user.service.kind=resource-fixture", "-c", f"user.service.revision={revision}",
               "-c", "limits.cpu=2", "-c", "limits.memory=512MiB", "-d", "root,size=1GiB")
        for role in ["persist", "persist-data"]:
            mutate("storage", "volume", "create", "fast", f"{name}-{role}", "--type", "filesystem",
                   "zfs.block_mode=false", "zfs.use_refquota=false", "size=1GiB")
            mutate("config", "device", "add", name, role, "disk", "pool=fast",
                   f"source={name}-{role}", f"path=/{role}")
        mutate("start", name)
        incus("exec", name, "--", "sh", "-ec",
              "echo original >/persist/retained; echo documents >/persist-data/retained; touch /root/root-only")
        before = query(f"instances/{name}")
        output = rotate(good=False)
        assert "needs a terminal" in output, output
        code, output = terminal("no")
        assert code != 0 and "rotation declined" in output
        assert not marker.exists()
        assert not list(Path("/var/lib/incus-backup/journals").glob(f"*{name}*.json"))
        assert query(f"instances/{name}")["status"] == "Running"
        assert query(f"instances/{name}")["expanded_devices"] == before["expanded_devices"]
        print("PASS: no and noninteractive refusal precede backup, shutdown and mutation", flush=True)

        shim("incus", f'''for arg do
          case "$arg" in /1.0/storage-pools/fast/resources\\?*)
            printf '%s\\n' '{{"space":{{"total":1,"used":0}}}}'; exit 0;;
          esac
        done
        exec '{incus_binary}' "$@"
        ''')
        assert "lacks free capacity" in rotate("--yes-resources", good=False)
        assert not marker.exists() and query(f"instances/{name}")["status"] == "Running"
        (shims / "incus").unlink()
        print("PASS: simulated insufficient pool capacity refuses rotation before backup", flush=True)

        # A changed plan is refused under the lock, even after explicit approval.
        shim("incus-backup", f'''if [ -e '{work}/drift' ]; then
          rm '{work}/drift'
          '{backup_binary}' with-lock -- '{incus_binary}' --force-local --project prod config set {name} limits.memory=640MiB
        fi
        exec '{backup_binary}' "$@"
        ''')
        (work / "drift").touch()
        output = rotate("--yes-resources", good=False)
        assert "current plan's approval token" in output, output
        assert query(f"instances/{name}")["status"] == "Running"
        record = resolve()
        assert "resource_changes" not in record
        print("PASS: drift after approval is refused without applying resources", flush=True)

        # Fail after real resource updates; intent/read-back evidence must survive.
        shim("incus", f'''for arg do
          if [ "$arg" = rebuild ] && [ -e '{work}/fail-rebuild' ]; then exit 83; fi
        done
        exec '{incus_binary}' "$@"
        ''')
        (work / "fail-rebuild").touch()
        code, output = terminal("yes")
        assert code != 0, output
        state = query(f"instances/{name}")
        assert state["status"] == "Stopped"
        assert state["expanded_config"]["limits.cpu"] == "1"
        assert state["expanded_config"]["limits.memory"] == "256MiB"
        assert state["expanded_devices"]["root"]["size"] == "2GiB"
        for role in ["persist", "persist-data"]:
            assert query(f"storage-pools/fast/volumes/custom/{name}-{role}")["config"]["size"] == "2GiB"
        record = json.loads(marker.read_text())
        assert len(record["resource_changes"]) == 6, record
        assert [event["phase"] for event in record["resource_changes"]] == ["applying", "applied"] * 3
        assert "lifecycle" in run(backup_binary, "with-lock", "--", "/bin/true", good=False)
        resolve()
        (work / "fail-rebuild").unlink()
        mutate("start", name)
        print("PASS: approved CPU/RAM changes and all three disk increases; failure retains journal and quotas", flush=True)

        # Identical limits require no confirmation; real rebuild preserves both volumes.
        output = rotate()
        assert "Completed rotate for prod/resource-fixture" in output, output
        assert not marker.exists()
        incus("exec", name, "--", "sh", "-ec",
              "test ! -e /root/root-only; grep -qx original /persist/retained; grep -qx documents /persist-data/retained")
        print("PASS: no-mismatch rotation completes with fresh Borg backup and retained data", flush=True)

        # Shrinkage and invalid topology fail before another backup or stop.
        mutate("config", "device", "set", name, "root", "size=3GiB")
        assert "storage shrink refused" in rotate("--yes-resources", good=False)
        assert not marker.exists() and query(f"instances/{name}")["status"] == "Running"
        print("PASS: storage shrink is refused even with --yes-resources", flush=True)

        mutate("stop", name, "--timeout", "120")
        mutate("delete", name)
        for role in ["persist", "persist-data"]:
            mutate("storage", "volume", "delete", "fast", f"{name}-{role}")
        mutate("image", "delete", image)
    finally:
        config.unlink()
        run("userdel", account)
        # Failed journals/guests are deliberately retained for inspection.
        shutil.rmtree(work)


if __name__ == "__main__":
    main()
