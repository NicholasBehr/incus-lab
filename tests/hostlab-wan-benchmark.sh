#!/usr/bin/env bash
# Restrict both delay queues to the nested, synthetic Borg server.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab ]]
[[ $# == 2 || ( $# == 3 && ( $3 == --dense || $3 == --images ) ) ]]
[[ $(hostname -s) == backup-guests-lab ]]
[[ -z $(compgen -e | grep '^BORG_' || true) ]]
modprobe sch_netem
veth=$(incus config get borg-server volatile.eth0.host_name --project test)
[[ $veth =~ ^veth[a-z0-9]+$ ]]
server() { incus exec borg-server --project test -- "$@"; }
tc qdisc add dev "$veth" root netem delay 40ms
trap 'tc qdisc del dev "$veth" root' EXIT
server tc qdisc add dev eth0 root netem delay 40ms
trap 'server tc qdisc del dev eth0 root; tc qdisc del dev "$veth" root' EXIT
ping -c 3 10.78.0.3 | tail -1

python3 - "$@" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys
import time

settings = json.loads(Path("/etc/backup-guests-environment.json").read_text())
if settings["BORG_REPO"] != "ssh://borg@10.78.0.3/./repo" or "/root/borg-backup-key" not in settings["BORG_RSH"]:
    sys.exit("unexpected lab configuration")
env = dict(os.environ, **{k: v for k, v in settings.items() if v})
mode = sys.argv[3] if len(sys.argv) == 4 else "--scale"
env["BORG_REPO"] += mode[1:]
commands = ("history scale-00 --json", "history --json", "prune --plan", "history scale-00 --verify")
for command in (("history --json",) if mode != "--scale" else commands):
    results = []
    for binary in sys.argv[1:3]:
        start = time.monotonic()
        results.append(subprocess.check_output([binary, *command.split()], env=env,
                                               stderr=subprocess.PIPE, timeout=300))
        print(binary, command, round(time.monotonic() - start, 3), flush=True)
    if results[0] != results[1]:
        sys.exit(f"{command}: output mismatch")
    if command == "history --json" and len(json.loads(results[0])) != {"--images": 256, "--dense": 8, "--scale": 192}[mode]:
        sys.exit("incomplete scale fixture")
PY
