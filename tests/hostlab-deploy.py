"""Only for the isolated NixOS loopback lab. See docs/backup-testing.md."""

import json
import os
import re
import runpy
import subprocess
import sys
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
        for n, label in enumerate(("one", "two"), 1):
            fp = fixture["build_image"](kind, label)
            incus(
                "image",
                "set-property",
                fp,
                f"user.service.version=1.0.{n}",
                f"user.service.artifact-{n}=verified",
            )
    assert len(json.loads(run("deploy", "images", "--json"))) == 4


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
        yes(t, b"Open credential setup")
        sudo(t)
        yes(t, b"Enroll fixture")
        yes(t, b"capture enrolled state")

    fixture["finish_create"](service, t, setup)
    assert incus("exec", service, "--", "test", "-f", "/persist/setup") == ""
    run("backup-guests", "doctor", service)
    assert "1.0.2" in execute("status", service)


def upgrade():
    assert "1.0.2" in execute("upgrade", "--all", "--plan")
    t = client("upgrade", "--all", "--detach")
    sudo(t)
    yes(t, b"rotate 2 service(s)")
    t.finish()
    job = re.search(rb"Job ([a-f0-9]{16})", t.buffer)[1].decode()
    assert job in run("deploy", "jobs")
    run("deploy", "follow", job)
    for kind in ("container", "virtual-machine"):
        service = "hostlab-restore-" + kind
        assert incus("config", "get", service, "volatile.base_image") == fixture["build_image"](
            kind, "two"
        )
        execute("health", service)
    assert "No newer" in execute("upgrade", "--all", "--plan")


def rollback(service, kind):
    point = incus("config", "get", service, "user.service.recovery-point")
    assert point.startswith("pre-upgrade-") and point in execute("rollback", service, "--list")
    assert "DATA-LOSS" in execute("rollback", service, point, "--plan")
    incus("exec", service, "--", "sh", "-ec", "echo post-upgrade >/persist/marker")
    t = client("rollback", service, point)
    sudo(t)
    yes(t, b"Apply these changes and restore?")
    t.finish(600)
    assert incus("config", "get", service, "volatile.base_image") == fixture["build_image"](kind, "one")
    assert incus("exec", service, "--", "cat", "/persist/marker") == "primary"
    run("deploy", "resume", service)


def rotate(service, kind):
    image = fixture["build_image"](kind, "two")
    alias = "fixture-" + kind + "-two"
    assert image in execute("rotate", service, alias, "--plan")
    refused = subprocess.run(
        ["deploy-guest", "rotate", "prod", service, image, "--yes-resources"],
        env=dict(os.environ, DEPLOY_REVIEWED_PLAN="0" * 64),
        capture_output=True,
        check=False,
    )
    assert refused.returncode != 0 and b"rotation plan changed" in refused.stderr
    assert b"running required off-host backup" not in refused.stderr
    t = client("rotate", service, alias)
    sudo(t)
    yes(t, b"rotate 1 service(s)")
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
            {"create": create, "rotate": rotate, "rollback": rollback}[action](service, kind)
    print("PASS", action, *tail)
