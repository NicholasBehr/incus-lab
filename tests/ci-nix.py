"""Keep Nix build output in a file and report activity times on CI."""

import csv
import json
import os
from pathlib import Path
import subprocess
import sys
import time


# Activity and result types from Nix's logging.hh.
ACTIVITIES = {100: "copy", 105: "build", 108: "substitute"}
BUILD_OUTPUT = {101, 104, 107}


def run(stage, arguments):
    report = Path(os.environ["RUNNER_TEMP"]) / "ci-report"
    report.mkdir(exist_ok=True)
    log = report / f"{stage}.log"
    active = {}
    timings = []
    started = time.monotonic()
    last_update = started

    print(f"{stage} started", file=sys.stderr, flush=True)
    with log.open("w") as output, subprocess.Popen(
        ["nix", "--log-format", "internal-json", "--print-build-logs", *arguments],
        stderr=subprocess.PIPE,
        text=True,
        errors="replace",
    ) as nix:
        for line in nix.stderr:
            now = time.monotonic()
            if line.startswith("@nix "):
                event = json.loads(line[5:])
                action = event["action"]
                kind = event.get("type")
                fields = event.get("fields") or []
                activity = event.get("id")
                if action == "start" and kind in ACTIVITIES and fields:
                    active[activity] = (ACTIVITIES[kind], fields[0], now)
                elif action == "stop" and activity in active:
                    label, path, start = active.pop(activity)
                    timings.append((now - start, label, path, start - started))
                message = event.get("msg") or event.get("text")
                if action == "result" and kind in BUILD_OUTPUT and fields:
                    path = active.get(activity, ("", "", 0))[1]
                    message = f"{Path(path).name}: {fields[0]}" if path else fields[0]
                if message:
                    output.write(f"{now - started:9.2f} {message}\n")
            else:
                output.write(f"{now - started:9.2f} {line}")

            if now - last_update >= 60:
                builds = sorted(
                    (start, Path(path).name)
                    for label, path, start in active.values()
                    if label == "build"
                )
                longest = builds[0][1] if builds else "none"
                print(
                    f"{stage} {now - started:.0f}s elapsed, {len(timings)} activities finished, "
                    f"{len(active)} active, oldest build {longest}",
                    file=sys.stderr,
                    flush=True,
                )
                last_update = now
        status = nix.wait()

    timings.sort(reverse=True)
    with (report / f"{stage}.tsv").open("w", newline="") as data:
        writer = csv.writer(data, delimiter="\t")
        writer.writerow(["seconds", "activity", "store_path", "started_at_seconds"])
        writer.writerows((f"{elapsed:.2f}", label, path, f"{start:.2f}") for elapsed, label, path, start in timings)

    result = "failed" if status else "passed"
    lines = [f"**{stage}** {result} in {time.monotonic() - started:.1f}s"]
    if timings:
        lines.extend(
            f"- {elapsed:.1f}s {label} `{Path(path).name}`"
            for elapsed, label, path, _ in timings[:8]
        )
    summary = "\n".join(lines) + "\n\n"
    print(summary, file=sys.stderr, end="", flush=True)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as job_summary:
        job_summary.write(summary)
    if status:
        with log.open("rb") as output:
            output.seek(max(0, log.stat().st_size - 32768))
            for line in output.read().splitlines()[-100:]:
                print(line.decode(errors="replace"), file=sys.stderr)
    return status if status >= 0 else 128 - status


if __name__ == "__main__":
    sys.exit(run(sys.argv[1], sys.argv[2:]))
