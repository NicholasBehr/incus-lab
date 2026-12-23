"""Only for the isolated NixOS loopback lab. See docs/backup-testing.md."""

import json
import os
import re
import runpy
import subprocess
import sys
import tempfile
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


def prepare():
    checkout = root / "checkout"
    # The fixture's Debian root has no NixOS activation. Recreate the
    # enrollment stub on every boot during its synthetic health check.
    for spec in checkout.glob("guests/*/deployment.nix"):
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
            fixture["build_image"](kind, label)
    assert len(json.loads(run("deploy", "images", "--json"))) == 6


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


def upgrade():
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
    assert "1.0.1 → 1.0.2 → 1.0.3" in execute("upgrade", "--all", "--plan")
    t = client("upgrade", "--all", "--detach")
    sudo(t)
    yes(t, b"upgrade 2 service(s)")
    t.finish()
    job = re.search(rb"Job ([a-f0-9]{16})", t.buffer)[1].decode()
    assert job in run("deploy", "jobs")
    run("deploy", "follow", job[:8], "--log")
    summary = json.loads(run("deploy","follow",job,"--json"))["job"]
    assert summary["state"]=="completed" and len(summary["services"])==2
    assert all(row["phase"]=="Completed" for row in summary["services"].values())
    for kind in ("container", "virtual-machine"):
        service = "hostlab-restore-" + kind
        assert incus("config", "get", service, "volatile.base_image") == fixture["build_image"](
            kind, "three"
        )
        execute("health", service)
    assert "No newer" in execute("upgrade", "--all", "--plan")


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
        with tempfile.TemporaryDirectory() as path:
            run("mount", "-t", "zfs", "-o", "ro", dataset, path)
            try:
                assert (Path(path) / "marker").read_text().strip() == expected
            finally:
                run("umount", path)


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


def explicit(service, kind):
    image = fixture["build_image"](kind, "three")
    assert image in execute("upgrade", service, "1.0.3", "--plan")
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
    if action == "prepare":
        prepare()
    elif action == "check":
        check_restored()
    elif action == "upgrade":
        upgrade()
    else:
        (kind,) = tail
        assert kind in ("container", "virtual-machine")
        service = "hostlab-restore-" + kind
        if action == "remove":
            remove(service)
        elif action == "recover":
            c["restore"](service, c["client"]("recover-host"), "primary", "secondary")
        else:
            {"create": create, "explicit": explicit, "restore": restore}[action](service, kind)
    print("PASS", action, *tail)
