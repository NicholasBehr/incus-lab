"""Acceptance on three paired, disposable test images. See docs/media-storage.md."""
import json
import secrets
import subprocess

PREFIX = "ml89-"
INCUS = ["incus", "--project", "test"]


def run(role, script):
    subprocess.run(
        [*INCUS, "exec", "lab-test:" + PREFIX + role, "-T", "--", "bash", "-eu"],
        input=script, text=True, check=True, timeout=45,
    )


def check_instances():
    rows = json.loads(subprocess.check_output(
        [*INCUS, "list", "lab-test:", PREFIX, "--format=json"]
    ))
    for role in ("media-library", "radarr", "sonarr"):
        guest, = [g for g in rows if g["name"] == PREFIX + role]
        assert guest["config"]["user.service.project"] == "test"
        assert guest["config"]["user.service.kind"] == role
        assert guest["expanded_config"]["security.privileged"] == "false"
        disks = {d["path"]: d for d in guest["expanded_devices"].values() if d["type"] == "disk"}
        assert disks["/persist"]["source"] == PREFIX + role + "-persist"
        if role == "media-library":
            assert disks["/data"]["source"] == PREFIX + role + "-data"
            assert disks["/data"]["pool"] == "bulk"
        else:
            assert "/data" not in disks


def exercise(role, cat, other):
    token = secrets.token_hex(12)
    source = f"/data/{cat}/torrents/{cat}/{token}"
    target = f"/data/{cat}/media/{cat}/{token}"
    run("media-library", f"""
        media-storage check-service
        install -o media-{role} -g media-{role} -m 0444 /etc/os-release {source}
    """)
    run(role, f"""
        media-storage check-client {role}
        runuser -u media-{role} -- bash -eu <<'INNER'
        test ! -e /data/.incoming
        test ! -e /data/media/{other}
        test ! -e /data/torrents/{other}
        cd /data
        # Arr opens its probe and separately calls ftruncate(0).
        probe=media/{cat}/{token}.probe
        echo stale > "$probe"
        truncate -s 0 "$probe"
        test ! -s "$probe"
        echo ready >> "$probe"
        test "$(cat "$probe")" = ready
        rm "$probe"
        ln torrents/{cat}/{token} media/{cat}/{token}.part
        mv media/{cat}/{token}.part media/{cat}/{token}
        if chmod 644 media/{cat}/{token}; then exit 1; fi
        if truncate -s 0 media/{cat}/{token}; then exit 1; fi
        if rm torrents/{cat}/{token}; then exit 1; fi
        if ln -s / media/{cat}/{token}.escape; then exit 1; fi
INNER
    """)
    run("media-library", f"""
        test {source} -ef {target}
        test "$(stat -c %h {source})" = 2
        runuser -u media-library -- rm {source}
        cmp /etc/os-release {target}
    """)
    run(role, f"runuser -u media-{role} -- rm /data/media/{cat}/{token}")


check_instances()
exercise("radarr", "movies", "tv")
exercise("sonarr", "tv", "movies")
