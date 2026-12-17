#!/usr/bin/env python3
"""Compare two backup-guests builds against unchanged synthetic SSH history."""
import argparse
import json
import os
from pathlib import Path
import socket
import statistics
import subprocess
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("candidate")
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    if (not Path("/etc/incus-backup-synthetic-host-lab").is_file()
            or socket.gethostname().split(".")[0] != "backup-guests-lab"
            or args.rounds < 1):
        parser.error("requires the disposable backup lab and positive rounds")
    env = {k: v for k, v in os.environ.items() if not k.startswith("BORG_")}
    configured = json.loads(Path("/etc/backup-guests-environment.json").read_text())
    if configured.get("BORG_REPO") != "ssh://borg@10.78.0.3/./repo":
        parser.error("unexpected synthetic repository")

    def measure(binary, command):
        start = time.monotonic()
        result = subprocess.run([binary, *command.split()], env=env, capture_output=True)
        duration = time.monotonic() - start
        if result.returncode:
            raise RuntimeError(f"{binary} {command}: {result.stderr.decode()}")
        return duration, result.stdout

    binaries = [args.baseline, args.candidate]
    _, before = measure(args.candidate, "history --json")
    print(f"{len(json.loads(before))} recovery points, median of {args.rounds} in seconds")
    for command in ("run hostlab-app --plan", "history hostlab-app --json", "history --json",
                    "history hostlab-app --verify", "prune --plan", "verify"):
        times = [[], []]
        for iteration in range(args.rounds):
            output = []
            for index in (iteration % 2, 1 - iteration % 2):
                duration, data = measure(binaries[index], command)
                if command.startswith("run "):
                    # Free bytes on live pools can change between queries.
                    plan = json.loads(data)
                    plan["pool_resources"] = sorted(plan["pool_resources"])
                    data = plan
                times[index].append(duration)
                output.append(data)
            if output[0] != output[1]:
                raise RuntimeError(f"output mismatch for {command}")
        old, new = map(statistics.median, times)
        print(f"{command:34} {old:7.3f}  {new:7.3f}  {old / new:5.2f}x", flush=True)
    if measure(args.candidate, "history --json")[1] != before:
        raise RuntimeError("history changed during the comparison")


if __name__ == "__main__":
    main()
