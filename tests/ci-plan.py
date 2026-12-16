"""Schedule all check groups without a complete, trusted cache result."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
import re
import subprocess
import sys
import time


def cache_options():
    name = os.environ.get("CI_CACHE_NAME", "")
    key = os.environ.get("CI_CACHE_PUBLIC_KEY", "")
    if not name and not key:
        return []
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", name) or not re.fullmatch(
        r"[a-zA-Z0-9.-]+:[a-zA-Z0-9+/=]+", key
    ):
        print("CI cache name or public key is missing or invalid. Building all groups.")
        return []
    return [f"https://{name}.cachix.org", key]


def cache_has_outputs(store, key, paths):
    try:
        verified = subprocess.run(
            [
                "nix", "store", "verify", "--store", store, "--no-contents",
                "--sigs-needed", "1", "--option", "trusted-public-keys", key, *paths,
            ],
            capture_output=True,
            text=True,
            timeout=25,
        )
    except subprocess.TimeoutExpired:
        return False, "cache lookup timed out"
    if verified.returncode:
        return False, "one or more outputs could not be verified"
    return True, "all outputs verified"


def plan(groups, outputs, cache):
    names = [name for checks in groups.values() for name in checks]
    if not names or len(names) != len(set(names)) or any(not checks for checks in groups.values()):
        raise ValueError("CI groups must have unique checks and cannot be empty")
    if outputs is not None:
        if sorted(names) != sorted(outputs):
            raise ValueError("CI groups must partition the flake checks exactly once")
        if any(not paths for paths in outputs.values()):
            raise ValueError("Every check must declare at least one output")
    elif cache:
        raise ValueError("Cache planning requires the expected check outputs")

    def check_group(item):
        group, checks = item
        started = time.monotonic()
        if not cache:
            return group, checks, False, "cache disabled", 0.0
        paths = sorted({path for check in checks for path in outputs[check]})
        hit, reason = cache_has_outputs(*cache, paths)
        return group, checks, hit, reason, time.monotonic() - started

    pending = []
    summary = ["| Check group | Checks | Decision | Lookup |", "| --- | ---: | --- | ---: |"]
    with ThreadPoolExecutor(max_workers=4) as workers:
        for group, checks, hit, reason, elapsed in workers.map(check_group, groups.items()):
            decision = "Reuse cached results" if hit else "Build"
            summary.append(f"| {group} | {len(checks)} | {decision} ({reason}) | {elapsed:.1f}s |")
            if not hit:
                pending.append({"group": group, "checks": checks})

    return pending, "\n".join(summary) + "\n"


if __name__ == "__main__":
    cache = cache_options()
    with open(sys.argv[1]) as groups_file:
        groups = json.load(groups_file)
    outputs = None
    if len(sys.argv) == 3:
        with open(sys.argv[2]) as outputs_file:
            outputs = json.load(outputs_file)
    pending, summary = plan(groups, outputs, cache)

    print(summary)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as job_summary:
        job_summary.write(summary)
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"cache_enabled={str(bool(cache)).lower()}", file=output)
        print(f"has_builds={str(bool(pending)).lower()}", file=output)
        print(f"matrix={json.dumps({'include': pending}, separators=(',', ':'))}", file=output)
