"""Only for the isolated NixOS loopback lab. See docs/backup-testing.md."""

import json
import os
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

c = runpy.run_path(str(Path(__file__).with_name("hostlab-console.py")))
run, incus, sudo, yes, fixture, admin, root = (
    c[k] for k in ("run", "incus", "sudo", "yes", "fixture", "admin", "root")
)
cli = c["binary"].with_name("deploy")


def client(*args):
    return c["Terminal"]("runuser", "-u", "admin", "--", admin / "start", cli, *args)


def execute(*args):
    t = client(*args)
    sudo(t)
    t.finish(600)
    return t.buffer.decode()


def prepare(automatic=False, limits=False):
    result = subprocess.run(["backup", "inventory"], text=True, capture_output=True)
    assert result.returncode and "trusted workstation" in result.stderr
    assert len(result.stderr.splitlines()) < 4
    # Emulate a new terminal pointing at an unavailable system agent.
    # The user's alternate socket belongs to a real ephemeral OpenSSH agent.
    start = admin / "start"
    original = start.read_text()
    try:
        start.write_text(original.replace('\n"$@"', """
mkdir -p "$HOME/.1password"
ln -s "$SSH_AUTH_SOCK" "$HOME/.1password/agent.sock"
SSH_AUTH_SOCK="$HOME/missing.sock" "$@"
"""))
        probe = c["client"]("check-profile")
        probe.finish(60)
        assert b"Selected 1Password" in probe.buffer
    finally:
        start.write_text(original)
        (admin / ".1password/agent.sock").unlink(missing_ok=True)
    checkout = root / "checkout"
    # The fixture's Debian root has no NixOS activation. Recreate the
    # enrollment stub on every boot during its synthetic health check.
    for spec in checkout.glob("guests/*/deployment.nix"):
        if automatic:
            spec.write_text(spec.read_text().replace(
                "schema = 2;", 'schema = 2; upgrade = { mode = "automatic"; allow = "minor"; };'
            ))
        command = """mkdir -p /run/current-system/sw/bin
cat >/run/current-system/sw/bin/enroll-service <<'EOF'
#!/bin/sh
case "$1" in
list) echo fixture ;;
enroll) test "$2" = fixture && touch /persist/setup ;;
status) test -f /persist/setup ;;
*) exit 1 ;;
esac
EOF
chmod 755 /run/current-system/sw/bin/enroll-service"""
        # /run is noexec in Debian VMs.
        command = command.replace(
            "cat >/run/current-system/sw/bin/enroll-service",
            "ln -sf /usr/local/bin/enroll-service /run/current-system/sw/bin/enroll-service\ncat >/usr/local/bin/enroll-service",
        )
        if automatic:
            # Only the isolated trial may simulate a failed data migration.
            # The same contract runs on the original and candidate roots.
            command += """
if [ "$(ls /sys/class/net)" = lo ]; then
    case "$(systemctl is-system-running 2>/dev/null || true)" in
        running|degraded) ;;
        *) exit 1 ;;
    esac
    if [ -f /persist/after-capture ]; then
        if [ -f /run/fail-candidate ]; then
            echo failed-primary >/persist/after-capture
            echo failed-secondary >/persist-data/after-capture
            exit 1
        fi
        test -f /run/check-original
        touch /persist/rollback-checked
    elif [ ! -f /run/trial-checked ]; then
        echo isolated >>/persist/trial-checks
        touch /run/trial-checked
    fi
fi"""
        spec.write_text(
            spec.read_text().replace(
                "health = [", 'health = [ [ "/bin/sh" "-ec" ' + json.dumps(command) + " ]"
            )
        )
    git = ["runuser", "-u", "nobody", "--", "git", "-C", checkout]
    run(
        *git,
        "-c",
        "user.name=Lab",
        "-c",
        "user.email=lab@example.invalid",
        "commit",
        "-qam",
        "synthetic setup",
    )
    for kind in ("container", "virtual-machine"):
        for label in ("one", "two", "three"):
            if limits and label == "two":
                spec = checkout / "guests" / kind / "deployment.nix"
                spec.write_text(spec.read_text().replace('cpu = "1"; memory = "768MiB";',
                                                         'cpu = "2"; memory = "1GiB";'))
            fixture["build_image"](kind, label)
    assert len(json.loads(run("deploy", "images", "--json"))) == 6
    if automatic:
        # Only this synthetic fixture substitutes the importer. The intermediate
        # revision is deliberately wrong until the first dispatch is rejected.
        attest(False)
        Path("/etc/incus-automatic-guests").touch(exist_ok=False)


def attest(valid):
    for image in json.loads(run("deploy", "images", "--json")):
        revision = image["revision"] if valid or image["version"] != "1.0.2" else "0" * 40
        run("backup-guests", "with-lock", "--", "incus", "--project", "prod",
            "image", "set-property", image["image"], "user.service.attested=" + revision)


def dispatch(inject=None, runner="backup-guests"):
    config = Path("/etc/backup-guests-instances.json")
    settings = json.loads(config.read_text())
    due = (int(time.time()) // 60 + 1) * 60
    settings["windows"]["night"] = run("env", "TZDIR=/etc/zoneinfo", "TZ=Europe/Zurich", "date", "-d", f"@{due}", "+%H:%M")
    settings["incremental_rotation"] = True
    settings["workers"] = 2
    config.write_text(json.dumps(settings))
    time.sleep(max(0, due + 1 - time.time()))
    cmd = [runner, "dispatch", "night"]
    with tempfile.TemporaryFile(mode="w+") as output:
        with subprocess.Popen(cmd, stdout=output, stderr=subprocess.STDOUT) as job:
            if inject:
                while job.poll() is None:
                    inject()
                    time.sleep(1)
            job.wait()
        output.seek(0)
        result = subprocess.CompletedProcess(cmd, job.returncode, output.read())
    print(result.stdout, flush=True)
    return result


def retained_file(dataset, filename):
    with tempfile.TemporaryDirectory() as mount:
        run("mount", "-t", "zfs", "-o", "ro", dataset, mount)
        try:
            path = Path(mount) / filename
            return path.read_text().strip() if path.exists() else None
        finally:
            run("umount", mount)


def zfs(dataset, key):
    return run("zfs", "get", "-H", "-o", "value", key, dataset)


def datasets(service):
    for pool, role, label in (("fast", "persist", "primary"), ("bulk", "persist-data", "secondary")):
        yield f"{pool}/custom/prod_{service}-{role}", f"{pool}/custom/prod_{service[:22]}-{role}", role, label


def automatic_failure(interrupt=False):
    marker = Path("/var/lib/incus-backup/journals/.lifecycle")
    assert not marker.exists()
    services = json.loads(run("deploy", "status", "--json"))
    assert {row["name"] for row in services} == {
        "hostlab-restore-container", "hostlab-restore-virtual-machine"
    }

    def identity(name):
        item, = json.loads(incus("list", name, "--format=json"))
        assert item["status"] == "Running"
        config = item["config"]
        nic, = [v for v in item["expanded_devices"].values() if v["type"] == "nic"]
        assert "user.service.isolation" not in config and "user.service.network-release" not in config
        return (config["volatile.uuid"], config["volatile.base_image"], config["user.service.revision"],
                nic, config.get("boot.autostart"))

    attest(True)
    before = {}
    guids = {}
    candidates = {}
    for row in services:
        service = row["name"]
        assert row["current"] == ("1.0.2" if interrupt else "1.0.1")
        before[service] = identity(service)
        candidates[service] = fixture["build_image"](row["kind"], "three" if interrupt else "two")
        for dataset, *_ in datasets(service):
            guids[dataset] = zfs(dataset, "guid")
        # Enable without starting. The first boot after the scheduled snapshot
        # writes to both mounts before the upgrade shutdown. Rebuild replaces
        # this temporary root, so recovery cannot silently recreate the writes.
        incus("exec", service, "--", "/bin/sh", "-ec", """
test ! -e /persist/after-capture
test ! -e /persist-data/after-capture
cat >/etc/systemd/system/late-write.service <<'EOF'
[Unit]
Description=Write after the scheduled snapshot
[Service]
Type=oneshot
TimeoutStartSec=40
ExecStart=/bin/sh -ec 'until test -f /persist/marker && test -f /persist-data/marker; do sleep 1; done; echo late-primary >/persist/after-capture; echo late-secondary >/persist-data/after-capture'
[Install]
WantedBy=multi-user.target
EOF
systemctl enable late-write.service
""")
    # The two Debian releases share their health contract. Supply a volatile
    # flag inside the isolated boot only, never through either guest volume.
    injected = set()

    def inject():
        for guest in json.loads(incus("list", "--format=json")):
            service = guest["name"]
            if guest["status"] != "Running" or any(
                d["type"] == "nic" for d in guest["expanded_devices"].values()
            ):
                continue
            image = guest["config"]["volatile.base_image"]
            assert guest["expanded_config"]["boot.autostart"] == "false"
            if (service, image) in injected:
                continue
            if image == candidates[service]:
                flag = "fail-candidate"
            else:
                assert image == before[service][1]
                flag = "check-original"
            result = subprocess.run(
                ["timeout", "4", "incus", "--project", "prod", "exec", service, "--",
                 "/bin/sh", "-ec", f'test "$(ls /sys/class/net)" = lo && touch /run/{flag}'],
                capture_output=True,
            )
            if result.returncode == 0:
                injected.add((service, image))

    if interrupt:
        # Keep the packaged runtime environment but fail the second native
        # restore. The real command runs for the first filesystem.
        assert Path("/etc/incus-backup-synthetic-host-lab").exists()
        with tempfile.TemporaryDirectory(dir="/root") as tmp:
            wrapper = Path(shutil.which("backup-guests")).resolve().read_text()
            assert wrapper.count('exec -a "$0"') == 1
            runner = Path(tmp) / "dispatch"
            runner.write_text(wrapper.replace('exec -a "$0"', f'export PATH={tmp}:$PATH\nexec -a "$0"'))
            runner.chmod(0o700)
            shim = Path(tmp) / "incus"
            shim.write_text(f"""#!/bin/sh
case "$*" in
  *"storage volume snapshot restore bulk "*) echo injected-interruption >&2; exit 1 ;;
esac
exec {shutil.which("incus")} "$@"
""")
            shim.chmod(0o700)
            failed = dispatch(inject, str(runner))
        assert failed.returncode and marker.exists(), failed.stdout
        for service in before:
            item, = json.loads(incus("list", service, "--format=json"))
            assert item["status"] == "Stopped"
            assert item["expanded_config"]["boot.autostart"] == "false"
            assert not any(d["type"] == "nic" for d in item["expanded_devices"].values())
            assert item["config"]["user.service.restoring"] == item["config"]["user.service.recovery-point"]
            for ds, _, role, label in datasets(service):
                expected = "late-" if role == "persist" else "failed-"
                assert retained_file(ds, "after-capture") == expected + label
        assert subprocess.run(["backup-guests", "run", "--yes"], capture_output=True).returncode
        return
    failed = dispatch(inject)
    assert failed.returncode, failed.stdout
    assert failed.stdout.count("paired rollback completed") >= len(before), failed.stdout
    operation = json.loads(marker.read_text())["id"]
    assert operation.startswith("scheduled-")
    for service, original in before.items():
        scheduled, = re.findall(
            rf"archived backup-guests-lab--prod--{service}--(backup-guests-[0-9]+-[0-9]+)",
            failed.stdout,
        )
        assert identity(service) == original
        assert (service, original[1]) in injected and (service, candidates[service]) in injected
        assert incus("config", "get", service, "user.service.failed-upgrade") == candidates[service]
        run("deploy", "health", service)
        incus("exec", service, "--", "test", "!", "-e", "/etc/systemd/system/late-write.service")
        incus("exec", service, "--", "test", "-f", "/persist/rollback-checked")
        point = incus("config", "get", service, "user.service.recovery-point")
        assert point.startswith("pre-upgrade-"), point
        for dataset, prefix, role, label in datasets(service):
            path = f"/{role}/after-capture"
            assert incus("exec", service, "--", "cat", path) == "late-" + label
            assert zfs(dataset, "guid") == guids[dataset]
            assert zfs(dataset, "origin") == "-"
            assert retained_file(f"{dataset}@snapshot-{scheduled}", "after-capture") is None
            assert retained_file(f"{dataset}@snapshot-{point}", "after-capture") == "late-" + label
        assert not incus("config", "get", service, "user.service.restoring")
        assert incus("config", "get", service, "user.service.shutdown-" + point)
    # Resolve only this synthetic operation, after inspecting both guests.
    run("backup-guests", "resolve-lifecycle", operation)
    assert not marker.exists()
    for service in before:
        run("backup-guests", "with-lock", "--", "incus", "--project", "prod",
            "config", "unset", service, "user.service.failed-upgrade")
        incus("exec", service, "--", "rm", "/persist/after-capture", "/persist-data/after-capture",
              "/persist/rollback-checked")
    attest(False)


def reviewed_limits():
    services = json.loads(run("deploy", "status", "--json"))
    assert len(services) == 2
    assert all(row["current"] == "1.0.1" for row in services)
    attest(True)
    result = dispatch()
    result.check_returncode()
    for row in services:
        service = row["name"]
        assert f"{service}: deployment contract changed, approval required" in result.stdout
        assert incus("config", "get", service, "volatile.base_image") == row["root"]
        run("backup-guests", "doctor", service)
    plan = execute("upgrade", "--all", "--plan")
    for message in ("limits.cpu: 1 -> 2", "limits.memory: 768MiB -> 1GiB", "Project memory"):
        assert plan.count(message) == 2, plan
    t = client("upgrade", "--all")
    sudo(t)
    yes(t, b"upgrade 2 service(s)")
    t.finish(1200)
    for row in services:
        service = row["name"]
        assert incus("config", "get", service, "volatile.base_image") == fixture["build_image"](row["kind"], "three")
        assert incus("config", "get", service, "limits.cpu") == "2"
        assert incus("config", "get", service, "limits.memory") == "1GiB"
        run("deploy", "health", service)
        run("backup-guests", "doctor", service)


def failed_limits():
    service = "hostlab-restore-container"
    spec = root / "checkout/guests/container/deployment.nix"
    original = spec.read_text()
    image = fixture["build_image"]("container", "three")
    assert incus("config", "get", service, "volatile.base_image") == image
    spec.write_text(original.replace('memory = "1GiB"', 'memory = "64GiB"'))
    fixture["build_image"]("container", "over-quota")
    blocked = subprocess.run(["deploy", "upgrade", service, "--plan"], text=True, capture_output=True)
    assert blocked.returncode and "insufficient project quota for memory" in blocked.stdout, blocked
    assert "planning upgrade for" not in blocked.stdout
    print("PASS quota diagnostic", flush=True)

    spec.write_text(original.replace('cpu = "2"; memory = "1GiB";', 'cpu = "1"; memory = "768MiB";')
                    .replace("health = [", 'health = [ [ "/bin/sh" "-ec" "echo dirty >/persist/marker; exit 1" ]'))
    bad = fixture["build_image"]("container", "bad-health")
    review = json.loads(run("deploy-guest", "upgrade-path", "prod", service, bad))["review"]
    failed = subprocess.run(["deploy-guest", "--apply-upgrade"], input=json.dumps(review),
                            text=True, capture_output=True, timeout=400)
    assert failed.returncode and "paired rollback completed" in failed.stderr, failed
    marker = json.loads(Path("/var/lib/incus-backup/journals/.lifecycle").read_text())
    applied = [e["change"]["after"] for e in marker["resource_changes"] if e["phase"] == "applied"]
    assert applied == ["1", "768MiB", "2", "1GiB"], applied
    for key, value in (("volatile.base_image", image), ("limits.cpu", "2"), ("limits.memory", "1GiB"),
                       ("user.service.failed-upgrade", bad)):
        assert incus("config", "get", service, key) == value
    assert incus("exec", service, "--", "cat", "/persist/marker") == "primary"
    run("deploy", "health", service)
    run("backup-guests", "resolve-lifecycle", marker["id"])


def storage_growth():
    for kind in ("container", "virtual-machine"):
        service = "hostlab-restore-" + kind
        previous = fixture["build_image"](kind, "three")
        assert incus("config", "get", service, "volatile.base_image") == previous
        revision = incus("config", "get", service, "user.service.revision")
        checkout = root / "checkout"
        path = f"guests/{kind}/deployment.nix"
        original = run("runuser", "-u", "nobody", "--", "git", "-C", checkout, "show", f"{revision}:{path}")
        (checkout / path).write_text(original.replace("4GiB", "5GiB").replace("256MiB", "384MiB")
                                     .replace('cpu = "2"; memory = "1GiB";', 'cpu = "1"; memory = "896MiB";'))
        image = fixture["build_image"](kind, "growth")
        guids = {ds: zfs(ds, "guid") for ds, *_ in datasets(service)}
        plan = json.loads(run("deploy-guest", "upgrade-path", "prod", service, image))
        for message in ("root: 4GiB -> 5GiB", "/persist:", "/persist-data:", "Project disk.fast",
                        "Project disk.bulk", "limits.cpu: 2 -> 1", "limits.memory: 1GiB -> 896MiB"):
            assert message in plan["summary"], plan
        run("deploy-guest", "--apply-upgrade", data=json.dumps(plan["review"]))
        assert incus("config", "get", service, "volatile.base_image") == image
        assert incus("config", "device", "get", service, "root", "size") == "5GiB"
        assert incus("config", "get", service, "limits.cpu") == "1"
        assert incus("config", "get", service, "limits.memory") == "896MiB"
        for ds, _, role, label in datasets(service):
            assert zfs(ds, "guid") == guids[ds]
            assert int(run("zfs", "get", "-Hp", "-o", "value", "quota", ds)) == 384 << 20
            assert incus("exec", service, "--", "cat", f"/{role}/marker") == label
        run("deploy", "health", service)
        run("backup-guests", "doctor", service)
        print("PASS storage growth", kind, flush=True)


def smaller_quotas():
    service = "hostlab-restore-container"
    spec = root / "checkout/guests/container/deployment.nix"
    original = spec.read_text()
    assert incus("config", "get", service, "volatile.base_image") == fixture["build_image"]("container", "growth")
    spec.write_text(original.replace("384MiB", "32MiB"))
    tiny = fixture["build_image"]("container", "too-small")
    cmd = ["deploy-guest", "upgrade-path", "prod", service]
    blocked = subprocess.run([*cmd, tiny], text=True, capture_output=True)
    assert blocked.returncode and "snapshot headroom" in blocked.stderr, blocked
    spec.write_text(original.replace("384MiB", "256MiB"))
    smaller = fixture["build_image"]("container", "smaller")
    plan = json.loads(run(*cmd, smaller))
    run("deploy-guest", "--apply-upgrade", data=json.dumps(plan["review"]))
    for ds, _, role, label in datasets(service):
        assert int(run("zfs", "get", "-Hp", "-o", "value", "quota", ds)) == 256 << 20
        assert incus("exec", service, "--", "cat", f"/{role}/marker") == label
    run("deploy", "health", service)
    run("backup-guests", "doctor", service)


def automatic():
    services = json.loads(run("deploy", "status", "--json"))
    assert len(services) == 2
    assert all(row["current"] == "1.0.1" and row["upgrade_policy"] == "minor"
               and row["automatic"] == "candidate" for row in services), services

    def history(service):
        return {point["archive"]: point["manifest"]["recovery_metadata"]["root_image"]
                for point in json.loads(run("backup-guests", "history", service, "--json"))}

    before = {row["name"]: history(row["name"]) for row in services}
    failed = {name: incus("config", "get", name, "user.service.recovery-point") for name in before}
    def usage():
        state = json.loads(run("incus", "query", "/1.0/projects/prod/state"))["resources"]
        return {key: value["usage"] for key, value in state.items() if key.startswith("disk.")}
    initial = usage()
    rejected = dispatch()
    assert rejected.returncode and "attestation" in rejected.stdout, rejected
    assert not Path("/var/lib/incus-backup/journals/.lifecycle").exists()
    for row in services:
        service = row["name"]
        assert incus("config", "get", service, "volatile.base_image") == row["root"]
        current = history(service)
        assert len(current.keys() - before[service].keys()) == 1, current
        before[service] = current
    for service, point in failed.items():
        if point:
            assert incus("config", "get", service, "user.service.shutdown-" + point)
    attest(True)
    guids = {dataset: zfs(dataset, "guid") for service in before for dataset, *_ in datasets(service)}
    result = dispatch()
    result.check_returncode()
    jobs = json.loads(run("backup", "jobs", "--json"))["jobs"]
    for row in services:
        service = row["name"]
        target = fixture["build_image"](row["kind"], "three")
        middle = fixture["build_image"](row["kind"], "two")
        assert incus("config", "get", service, "volatile.base_image") == target
        run("deploy", "health", service)
        assert incus("exec", service, "--", "cat", "/persist/trial-checks").splitlines() == [
            "isolated", "isolated"
        ]
        assert initial and usage() == initial
        for dataset, *_ in datasets(service):
            assert zfs(dataset, "guid") == guids[dataset]
            assert zfs(dataset, "origin") == "-"
        check_shutdown(service)
        run("backup-guests", "doctor", service)
        current = history(service)
        fresh = current.keys() - before[service].keys()
        # The scheduled capture plus one verified point per new root.
        assert len(fresh) == 3 and {current[a] for a in fresh} == {row["root"], middle, target}, current
        scheduled, = [a for a in fresh if current[a] == row["root"]]
        assert "Using scheduled recovery point" in result.stdout
        assert any(j["command"] == "dispatch night" and
                   j["services"].get(service, {}).get("archive") == scheduled and
                   j["services"][service]["image_cached"] for j in jobs), scheduled
        before[service] = current
    # A persistent timer replay in the same nominal window must be a no-op.
    run("backup-guests", "dispatch", "night")
    assert all(history(service) == points for service, points in before.items())


def stopped_proof():
    # Never ask for a real host installation. Only the test VM has this stub.
    unit = run("systemctl", "cat", "incus-host-auto@1.service")
    assert "/run/auto-since" in unit
    stamp = Path("/run/auto-since")
    previous = stamp.read_text() if stamp.exists() else ""
    vm = "hostlab-restore-virtual-machine"
    if json.loads(incus("list", vm, "--format=json"))[0]["status"] == "Running":
        run("backup-guests", "with-lock", "--", "incus", "--project", "prod", "stop", vm)
    Path("/etc/incus-automatic-host").touch()
    dispatch().check_returncode()
    states = {i["name"]: i["status"] for i in json.loads(incus("list", "--format=json"))}
    assert states == {vm: "Stopped", "hostlab-restore-container": "Running"}, states
    for _ in range(50):
        if stamp.exists() and stamp.read_text() != previous:
            break
        time.sleep(0.1)
    proof = json.loads(Path("/run/incus-backup/fleet-receipt.json").read_text())
    assert stamp.read_text() != previous and proof["since"] == stamp.read_text().strip()
    assert proof["points"].keys() == states.keys()


def create(service, kind):
    image = fixture["build_image"](kind, "one")
    assert image in execute("create", service, image, "--plan")
    t = client("create", service, image)
    sudo(t)
    yes(t, b"Allow signed enrollment")
    yes(t, b"and escrow its recovery material")
    yes(t, b"Apply this restricted writer change")
    t.read(b"Escrow readback and recovery verified.", 240)

    def setup(t):
        sudo(t)
        t.read(b"Verified backup-evidence-")
        yes(t, b"Open credential setup")
        sudo(t)
        yes(t, b"Enroll fixture")
        yes(t, b"capture enrolled state")

    fixture["finish_create"](service, t, setup)
    assert incus("exec", service, "--", "test", "-f", "/persist/setup") == ""
    run("backup-guests", "doctor", service)
    assert "1.0.3" in execute("status", service)
    c["check_inventory"](service, len(json.loads(run("backup-guests", "history", service, "--json"))))


def check_dispatch_time():
    # The isolated host has no window timers. Give it one randomized
    # calendar timer and compare the CLI against the actual queue.
    name = "backup-guests-window@night.timer"
    timer = Path("/run/systemd/system") / name
    assert not timer.exists() and not json.loads(run("systemctl", "list-timers", "--all", "--output=json", name))
    timer.write_text("[Timer]\nOnCalendar=*-*-* 03:15:00\nRandomizedDelaySec=3600\nUnit=basic.target\n")
    try:
        run("systemctl", "daemon-reload")
        run("systemctl", "start", name)
        queued, = json.loads(run("systemctl", "list-timers", "--all", "--output=json", name))
        rows = json.loads(run("backup", "status", "--json"))["services"]
        assert rows and all(r["next_dispatch"] == queued["next"] // 1_000_000 for r in rows)
    finally:
        run("systemctl", "stop", name)
        timer.unlink()
        run("systemctl", "daemon-reload")


def upgrade():
    check_dispatch_time()
    for kind in ("container", "virtual-machine"):
        service = "hostlab-restore-" + kind
        skipped = subprocess.run(
            [
                "deploy-guest",
                "upgrade",
                "prod",
                service,
                fixture["build_image"](kind, "three"),
                "--plan",
            ],
            capture_output=True,
        )
        assert skipped.returncode and b"required intermediate" in skipped.stderr, skipped.stderr
    config = Path("/etc/backup-guests-instances.json")
    settings = json.loads(config.read_text())
    assert not settings.get("incremental_rotation")
    assert "Volume checks   full readback" in execute("upgrade", "--all", "--plan")
    settings["incremental_rotation"] = True
    config.write_text(json.dumps(settings))
    plan = execute("upgrade", "--all", "--plan")
    for expected in ("1.0.1 → 1.0.2 → 1.0.3", "Volume checks   incremental candidate",
                     "Resources and persistent volumes unchanged", "Downtime", "backup restore"):
        assert plan.count(expected) == 2, plan
    assert "2 eligible" in plan and "0 blocked" in plan
    # Hide one prerequisite, leaving the other service eligible. Planning
    # must report both and applying must fail before any safety capture.
    middle = fixture["build_image"]("container", "two")

    def artifact(value):
        run("backup-guests", "with-lock", "--", "incus", "--project", "prod",
            "image", "set-property", middle, "user.service.artifact-2=" + value)
    artifact("unverified")
    try:
        blocked = subprocess.run(["deploy", "upgrade", "--all"], text=True, capture_output=True)
        assert blocked.returncode and "1 eligible" in blocked.stdout and "1 blocked" in blocked.stdout, blocked
        assert "Import required release" in blocked.stdout, blocked
    finally:
        artifact("verified")

    def baselines():
        return {row["name"]: row["full_read"] for row in json.loads(
            run("backup-guests", "status", "--json"))["services"]}

    before = baselines()
    # A fresh file must be read during the first safety backup. Across both
    # root changes the pinned, unchanged volume should avoid a second hash.
    sample = "/persist-data/rotation-hash-fixture"
    digests = {}
    for service in before:
        incus("exec", service, "--", "dd", "if=/dev/urandom", "of=" + sample,
              "bs=1M", "count=4", "conv=excl,fsync")
        digests[service] = incus("exec", service, "--", "sha256sum", sample)
    t = client("upgrade", "--all", "--detach")
    sudo(t)
    yes(t, b"upgrade 2 service(s)")
    t.finish()
    job = re.search(rb"Job ([a-f0-9]{16})", t.buffer)[1].decode()
    assert job in run("deploy", "jobs")
    run("deploy", "follow", job[:8], "--log")
    summary = json.loads(run("deploy","follow",job,"--json"))["job"]
    assert summary["state"]=="completed" and len(summary["services"])==2
    assert "Finished 2/2" in run("deploy","follow",job)
    for row in summary["services"].values():
        assert row["phase"] == "Completed" and row["versions"] == ["1.0.2", "1.0.3"], row
        assert row["downtime_ms"] > 0 and row["offline_since_ms"] is None, row
        assert all(row["timings_ms"][key] > 0 for key in ("Isolated rebuild", "Offline health")), row
    for kind in ("container", "virtual-machine"):
        service = "hostlab-restore-" + kind
        assert incus("config", "get", service, "volatile.base_image") == fixture["build_image"](
            kind, "three"
        )
        execute("health", service)
        jobs = json.loads(run("backup", "jobs", "--json"))["jobs"]
        for phase in ("pre-upgrade", "post-upgrade"):
            captures = [j["services"][service] for j in jobs if j["command"] == f"{phase} {service}"]
            assert len(captures) == 2 and len({row["archive"] for row in captures}) == 2
            assert all(row["transfer_ms"] > 0 and row["phase"] == "Completed" for row in captures)
            if phase == "pre-upgrade":
                assert max(row["hashed"] for row in captures) >= 4 * 2**20, captures
            else:
                assert all(row["reused"] >= 4 * 2**20 and not row["image_cached"]
                           for row in captures), captures
        assert incus("exec", service, "--", "sha256sum", sample) == digests[service]
        status, = json.loads(run("backup", "status", service, "--json"))["services"]
        assert status["capture_metrics"]["reused_bytes"] >= 4 * 2**20, status
        assert status["pools"]["fast"]["reserve"] > 0, status
        detail = run("backup", "history", service, "--latest", "--details")
        assert "post-upgrade " + service in detail and "Borg average" in detail
        assert "post-upgrade " + service in run("backup", "doctor", service)
    assert baselines() == before, "incremental upgrade unexpectedly renewed full readback"
    assert "No newer" in execute("upgrade", "--all", "--plan")


def expired_evidence(service):
    # Exercise the actual rotation worker after expiring only this fixture's receipt.
    def status():
        return json.loads(run("backup-guests", "status", service, "--json"))["services"][0]

    before = status()
    assert before["rotation_verification"] == "incremental candidate"
    binding = json.loads((fixture["registry"] / (before["service_id"] + ".json")).read_bytes())
    receipt = Path("/var/lib/incus-backup") / ("verified-" + binding["repo"] + ".json")
    evidence = json.loads(receipt.read_bytes())
    evidence["full_read"] = int(time.time()) - 41 * 86400
    receipt.write_text(json.dumps(evidence))
    assert status()["rotation_verification"] == "full"
    result = subprocess.run(["backup-guests", "rotation-capture", service],
                            text=True, capture_output=True, check=True)
    assert "No recent verified baseline" in result.stderr, result.stderr
    assert status()["full_read"] > before["full_read"]


def check_retained(service):
    point = incus("config", "get", service, "user.service.recovery-point")
    assert point.startswith("pre-rollback-")
    suffix = point.removeprefix("pre-rollback-")
    for pool, role, expected in (
        ("fast", "persist", "post-upgrade"),
        ("bulk", "persist-data", "changed"),
    ):
        dataset = f"{pool}/custom/prod_{service[:22]}-{role}-retained-{suffix}"
        assert run("zfs", "get", "-H", "-o", "value", "mounted", dataset) == "no"
        assert retained_file(dataset, "marker") == expected


def restore(service, kind):
    point = incus("config", "get", service, "user.service.recovery-point")
    assert point.startswith("pre-upgrade-")
    for version in ("1.0.2", "1.0.3"):
        assert subprocess.run(
            ["deploy", "upgrade", service, version, "--plan"], capture_output=True
        ).returncode
    listing = run("backup", "restore", service, "--list")
    assert point in listing and "1.0.2" in listing, listing
    assert re.search(r"yes +yes +[a-f0-9]{12} +backup-guests-", listing), listing
    archived = re.search(r"- +yes +[a-f0-9]{12} +(backup-guests-[0-9-]+)", listing)[1]
    assert "Borg extracts directly" in run("backup", "restore", service, archived, "--plan")
    assert "Using local ZFS" in run("backup", "restore", service, "--latest", "--plan")
    assert "DATA-LOSS" in run("backup", "restore", service, point, "--plan")
    incus(
        "exec",
        service,
        "--",
        "sh",
        "-ec",
        "echo post-upgrade >/persist/marker; echo changed >/persist-data/marker",
    )
    t = c["client"]("restore", service)
    sudo(t)
    menu = t.read(b"Select recovery point", 180)
    row = next(line.split(".")[0] for line in menu.splitlines() if point in line)
    os.write(t.fd, row.encode() + b"\n")
    yes(t, b"Apply these changes and restore?")
    t.finish(600)
    assert incus("config", "get", service, "volatile.base_image") == fixture["build_image"](kind, "two")
    assert incus("exec", service, "--", "cat", "/persist/marker") == "primary"
    assert incus("exec", service, "--", "cat", "/persist-data/marker") == "secondary"
    check_retained(service)
    run("deploy", "resume", service)


def headroom(service, kind):
    assert Path("/etc/incus-backup-synthetic-host-lab").exists()
    image = fixture["build_image"](kind, "three")
    cmd = ["deploy-guest", "upgrade-path", "prod", service, image]
    run(*cmd)
    dataset = next(datasets(service))[0]
    sample = "/persist/headroom-test"
    try:
        incus("exec", service, "--", "dd", "if=/dev/urandom", f"of={sample}",
              "bs=1M", "count=204", "conv=fsync,excl")
        run("zpool", "sync", "fast")
        assert int(run("zfs", "get", "-Hp", "-o", "value", "available", dataset)) < 64 * 2**20
        result = subprocess.run(cmd, text=True, capture_output=True)
        assert result.returncode and "snapshot headroom" in result.stderr, result
        assert incus("exec", service, "--", "cat", "/persist/marker") == "primary"
    finally:
        incus("exec", service, "--", "rm", "-f", sample)
    run("zpool", "sync", "fast")
    run(*cmd)


def explicit(service, kind):
    image = fixture["build_image"](kind, "three")
    assert image[:12] in execute("upgrade", service, "1.0.3", "--plan")
    review = json.loads(run("deploy-guest", "upgrade-path", "prod", service, image))["review"]
    for key, message in (("uuid", b"upgrade route changed"), ("token", b"upgrade plan changed")):
        changed = json.loads(json.dumps(review))
        if key == "uuid":
            changed["route"]["uuid"] = "replacement"
        else:
            changed["token"] = "0" * 64
        refused = subprocess.run(
            ["deploy-guest", "--apply-upgrade"],
            input=json.dumps(changed).encode(),
            capture_output=True,
            check=False,
        )
        assert refused.returncode != 0 and message in refused.stderr, refused.stderr
        assert b"running required off-host backup" not in refused.stderr
    t = client("upgrade", service, "1.0.3")
    sudo(t)
    yes(t, b"upgrade 1 service(s)")
    t.finish(600)
    assert incus("config", "get", service, "volatile.base_image") == image
    run("backup-guests", "doctor", service)
    check_shutdown(service)


def check_shutdown(service):
    point = incus("config", "get", service, "user.service.recovery-point")
    assert point.startswith("pre-upgrade-")
    item, = json.loads(incus("list", service, "--format=json"))
    cfg = item["config"]
    # An explicit restore can leave records for retained, displaced filesystems.
    # Only one shutdown set may belong to the active filesystems.
    records = {k.removeprefix("user.service.shutdown-"): json.loads(v)
               for k, v in cfg.items() if k.startswith("user.service.shutdown-")}
    assert records[point]["uuid"] == cfg["volatile.uuid"]
    for dataset, _, role, _ in datasets(service):
        guid = int(zfs(dataset, "guid"))
        assert [p for p, r in records.items() if r["members"][role][0] == guid] == [point]
        assert records[point]["members"][role][1] == int(zfs(f"{dataset}@snapshot-{point}", "guid"))
        snapshots = run("zfs", "list", "-H", "-r", "-o", "name", "-t", "snapshot", dataset).splitlines()
        assert [s for s in snapshots if "@snapshot-pre-upgrade-" in s] == [f"{dataset}@snapshot-{point}"], snapshots
        assert len([s for s in snapshots if "@snapshot-backup-guests-" in s]) == 1, snapshots


def remove(service):
    assert service in execute("remove", service, "--plan")
    t = client("remove", service)
    sudo(t)
    yes(t, b"Apply these changes and remove?")
    sudo(t)
    yes(t, b"Apply this restricted writer change")
    yes(t, b"Check denial on both ports?")
    for marker in (
        b"Add holds",
        b"Approve removals",
        b"Full data check",
        b"Restore drill",
        b"Free storage",
        b"Required reserve",
    ):
        t.read(marker)
        t.answer("")
    yes(t, b"Sign the ")
    t.finish()
    assert not json.loads(incus("list", service, "--format=json"))


def check_restored():
    services = json.loads(run("deploy", "status", "--json"))
    assert len(services) == 2
    assert all(r["instance"] == "Running" and r["phase"] == "protected" for r in services)
    for row in services:
        execute("health", row["name"])
    # No agent or op available. Resume of a protected guest must not touch escrow.
    t = c["Terminal"](
        "runuser",
        "-u",
        "admin",
        "--",
        "env",
        "-u",
        "SSH_AUTH_SOCK",
        "PATH=" + str(admin) + ":/run/current-system/sw/bin",
        cli,
        "resume",
        services[0]["name"],
    )
    sudo(t)
    t.finish(300)
    assert b"Recovery point verified" in t.buffer and b"Storage administrator" not in t.buffer
    assert "upgrade --all" in execute("jobs")
    assert "upgrade --all" not in run("backup", "jobs")


if __name__ == "__main__":
    action, *tail = sys.argv[1:]
    if action in ("prepare", "prepare-automatic"):
        prepare(action == "prepare-automatic")
    elif action == "prepare-limits":
        prepare(automatic=True, limits=True)
    elif action == "reviewed-limits":
        reviewed_limits()
    elif action == "failed-limits":
        failed_limits()
    elif action == "storage-growth":
        storage_growth()
    elif action == "smaller-quotas":
        smaller_quotas()
    elif action == "automatic":
        automatic()
    elif action == "automatic-interrupt":
        automatic_failure(interrupt=True)
    elif action == "automatic-failure":
        automatic_failure()
    elif action == "stopped-proof":
        stopped_proof()
    elif action == "check":
        check_restored()
    elif action == "upgrade":
        upgrade()
    else:
        (kind,) = tail
        assert kind in ("container", "virtual-machine")
        service = "hostlab-restore-" + kind
        if action == "expired":
            expired_evidence(service)
        elif action == "remove":
            remove(service)
        elif action == "recover":
            c["restore"](service, c["client"]("recover-host"), "primary", "secondary")
        else:
            {"create": create, "explicit": explicit, "restore": restore, "headroom": headroom}[action](service, kind)
    print("PASS", action, *tail)
