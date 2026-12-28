"""Exercise four pre-provisioned disposable containers. See docs/media-storage.md."""
import json
import secrets
import subprocess

INCUS = ["incus", "--project", "test"]
PREFIX = "lab-test:mc-"
VOLUME = "mc-library"


def run(role, script):
    subprocess.run(
        [*INCUS, "exec", PREFIX + role, "-T", "--", "/run/current-system/sw/bin/bash", "-eu"],
        input="export PATH=/run/current-system/sw/bin\n" + script, text=True, check=True,
    )


for role in ("reader", "movies", "tv", "sync"):
    config = json.loads(subprocess.check_output(
        [*INCUS, "list", "lab-test:", "mc-" + role, "--format=json"]
    ))
    if len(config) != 1 or config[0]["name"] != "mc-" + role:
        raise RuntimeError("unexpected test instance")
    device = config[0]["expanded_devices"]["data"]
    expected = dict(type="disk", source=VOLUME, pool="bulk", path="/data")
    if not expected.items() <= device.items() or device.get("dependent") == "true":
        raise RuntimeError(f"unexpected disk on {role}")
    mode = "reader" if role == "reader" else "writer"
    run(role, f"/root/media-storage check-{mode} test {VOLUME}")
    wrong = "writer" if role == "reader" else "reader"
    run(role, f"""
        if /root/media-storage check-{wrong} test {VOLUME}; then exit 1; fi
        if /root/media-storage check-{mode} test wrong-volume; then exit 1; fi
    """)

# Use unique fixture names and never remove data recursively.
name = "fixture-" + secrets.token_hex(12)
for category, other, uid in [("movies", "tv", 1901), ("tv", "movies", 1902)]:
    stage = f"/data/.incoming/{name}"
    release = f"/data/torrents/{category}/{name}"
    library = f"/data/media/{category}/{name}"
    sync = "setpriv --reuid=1904 --regid=1904 --groups=1901,1902"
    run("sync", f"""
        {sync} bash -eu -c '
            mkdir -m 770 {stage}
            echo {name} > {stage}/file
            chgrp {uid} {stage} {stage}/file
            chmod 664 {stage}/file
            test ! -e {release}
            mv -Tn {stage} {release}
            test ! -e {stage}
            test ! -x /data/media/{category}
        '
    """)
    manager = f"setpriv --reuid={uid} --regid={uid} --clear-groups"
    run(category, f"""
        {manager} bash -eu -c '
            test ! -x /data/.incoming
            test ! -x /data/media/{other}
            test ! -x /data/torrents/{other}
            ln {release}/file {library}
            test {library} -ef {release}/file
        '
    """)
    run("reader", f"""
        setpriv --reuid=1905 --regid=1905 --clear-groups bash -eu -c '
            test ! -x /data/.incoming
            test ! -x /data/torrents/{category}
            test "$(cat {library})" = {name}
            test ! -w {library}
            test ! -w /data/media/{category}
        '
        if touch {library}; then exit 1; fi
    """)
    run("sync", f"""
        {sync} unlink {release}/file
        {sync} rmdir {release}
    """)
    run(category, f"""
        test "$(stat -c %h {library})" = 1
        test "$(cat {library})" = {name}
        {manager} unlink {library}
    """)
    print(f"{category} passed")
