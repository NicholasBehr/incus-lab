"""Schedule individual checks and releases against a verified main baseline."""

from concurrent.futures import ThreadPoolExecutor
import importlib
import json
import os
from pathlib import Path
import re
import subprocess
import time


def cache_options():
    name = os.environ.get("CI_CACHE_NAME", "")
    key = os.environ.get("CI_CACHE_PUBLIC_KEY", "")
    if not name and not key:
        return []
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", name) or not re.fullmatch(
        r"[a-zA-Z0-9.-]+:[a-zA-Z0-9+/=]+", key
    ):
        print("CI cache name or public key is missing or invalid. Checking remaining outputs locally.")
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


def plan(groups, outputs, cache, baseline, prepared):
    names = [name for checks in groups.values() for name in checks]
    if not names or len(names) != len(set(names)) or any(not checks for checks in groups.values()):
        raise ValueError("CI groups must have unique checks and cannot be empty")
    if sorted(names) != sorted(outputs):
        raise ValueError("CI groups must partition the flake checks exactly once")
    if any(not paths for paths in outputs.values()):
        raise ValueError("Every check must declare at least one output")
    final = {f"{guest}-offline" for guest in prepared}
    if not final <= outputs.keys():
        raise ValueError("Missing offline check for a prepared guest")

    def select(item):
        group, checks = item
        started = time.monotonic()
        unchanged = [n for n in checks if n not in final and outputs[n] == baseline.get(n)]
        candidates = [n for n in checks if n not in final and n not in unchanged]
        count = len(candidates)
        if candidates and cache:
            paths = sorted({path for n in candidates for path in outputs[n]})
            hit, _ = cache_has_outputs(*cache, paths)
            if hit:
                candidates = []
        return (group, candidates, len(unchanged), count - len(candidates),
                len(final.intersection(checks)), time.monotonic() - started)

    pending = []
    # Run remaining checks for a releasing guest on the image builder.
    # Its Nix store already contains the closure, even on a cold cache.
    prepare = {guest: [] for guest in prepared}
    summary = ["| Group | Verified base | Cache | Final image | Run | Lookup |",
               "| --- | ---: | ---: | ---: | --- | ---: |"]
    with ThreadPoolExecutor(max_workers=4) as workers:
        for group, checks, reused, cached, offline, elapsed in workers.map(select, groups.items()):
            summary.append(f"| {group} | {reused} | {cached} | {offline} | {', '.join(checks) or '—'} | {elapsed:.1f}s |")
            if group in prepare:
                prepare[group] = checks
            elif checks:
                pending.append({"group": group, "checks": checks})
    jobs = [{"guest": guest, "checks": checks} for guest, checks in prepare.items()]
    return pending, jobs, "\n".join(summary) + "\n"


def gateway_changed(root):
    versions, artifacts = [], []
    for tree in ("nix-base", "nix-source"):
        versions.append(importlib.import_module("guest-releases").version(
            (root / tree / "hosts/gateway/VERSION").read_text()))
        paths = json.loads((root / f"{tree}-gateway.json").read_text())
        if len(paths) != 2 or not all(path.endswith(".drv") for path in paths):
            raise ValueError("Missing gateway release input")
        artifacts.append(paths)
    if versions[1] < versions[0]:
        raise ValueError("Gateway version decreased")
    if versions[0] == versions[1] and artifacts[0] != artifacts[1]:
        raise ValueError("Gateway installer or ISO changed. Bump hosts/gateway/VERSION")
    return versions[0] != versions[1]


def main():
    root = Path(os.environ["RUNNER_TEMP"])
    base, head = root / "nix-base", root / "nix-source"
    before, after = (json.loads((root / f"{name}.json").read_text()) for name in ("before", "after"))
    guests = importlib.import_module("guest-releases").compare(
        base, head, {base: before["guestReleases"], head: after["guestReleases"]})
    trusted = os.environ.get("BASE_VERIFIED") == "true"
    is_main = os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF"] == "refs/heads/main"
    cache = cache_options()
    checks = after["ciCheckOutputs"]
    baseline = before["ciCheckOutputs"] if trusted else {}
    matrix, jobs, summary = plan(after["ciCheckGroups"], checks, cache, baseline, guests if is_main else [])
    if checks["host-incus-lab"] != [after["ciHostSystem"]]:
        raise ValueError("Incus host check does not cover the requested system")
    gateway = gateway_changed(root)
    results = {
        "gateway": gateway,
        "matrix": {"include": matrix},
        "guests": guests,
        "has_builds": bool(matrix),
        "cache_enabled": bool(cache),
        "prepare": bool(jobs),
        "prepared": {"include": jobs},
    }
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as output:
        print(f"Verified main base: {trusted}. Gateway release: {gateway}. Guest releases: {', '.join(guests) or 'none'}.\n", file=output)
        print(summary, file=output)
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        for key, value in results.items():
            print(f"{key}={json.dumps(value, separators=(',', ':'))}", file=output)
        print(f"system_path={after['ciHostSystem']}", file=output)


if __name__ == "__main__":
    main()
