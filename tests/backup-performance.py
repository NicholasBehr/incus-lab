"""Local Borg 1.4.5 experiments. All repositories are newly created here."""
import datetime
import json
import os
from pathlib import Path
import re
import resource
import secrets
import shlex
import threading
import statistics
import subprocess
import sys
import tempfile
import time


def transport():
    # A single SSH-equivalent stdio session without network or SSH framing.
    # Forward only to a local server confined to this temporary directory.
    if os.environ.get("BORG_BASE_DIR") != str(Path.cwd()) or not Path("up").is_file():
        raise SystemExit("fixture directory required")
    with subprocess.Popen(["borg", "serve", "--restrict-to-repository", str(Path.cwd() / "repo")],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0) as child:
        def pump(src, dst, label):
            log = os.open(label, os.O_WRONLY | os.O_APPEND)
            while chunk := os.read(src, 65536):
                os.write(log, (str(len(chunk)) + "\n").encode())
                while chunk:
                    chunk = chunk[os.write(dst, chunk):]
            os.close(log)
            if label == "up":
                child.stdin.close()
        thread = threading.Thread(target=pump, args=(0, child.stdin.fileno(), "up"), daemon=True)
        thread.start()
        pump(child.stdout.fileno(), 1, "down")
        return child.wait()


def counts():
    return tuple(sum(map(int, Path(label).read_text().splitlines())) for label in ("up", "down"))


def borg(*args):
    return subprocess.check_output(["borg", *args], env=env)


def read(point, baseline=None, fail=False):
    before = counts()
    start = time.monotonic()
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    request = [point, "manifest.json", True, True, baseline]
    result = subprocess.run([reader, "list", target], env=env, capture_output=True,
                            input=json.dumps(request) + "\n", text=True)
    elapsed = time.monotonic() - start
    end = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = end.ru_utime + end.ru_stime - usage.ru_utime - usage.ru_stime
    if fail:
        assert result.returncode and "Cannot read" in result.stderr, result.stderr
        return
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout.splitlines()[-1]) == "{}"
    if baseline:
        report = re.search(r"read ([0-9,]+) bytes, reused ([0-9,]+)", result.stderr)
        actual, reused = [int(v.replace(",", "")) for v in report.groups()]
        assert actual + reused == 256 * 2**20
    else:
        actual, reused = 256 * 2**20, 0
    return elapsed, cpu, actual, reused, *(b-a for a,b in zip(before, counts()))


def segments():
    return set(Path("repo/data").glob("*/*"))


def corrupt(paths, reused):
    # Damage an incompressible payload in the largest newly written segment.
    path = max(paths, key=lambda p: p.stat().st_size)
    assert path.stat().st_size > 2**20
    with path.open("r+b", buffering=0) as f:
        f.seek(65536)
        original = f.read(1)
        f.seek(65536)
        f.write(bytes([original[0] ^ 1]))
        try:
            read("changed", "base", fail=not reused)
            read("changed", fail=True)
        finally:
            f.seek(65536)
            f.write(original)
    read("changed")
    print("corruption", "reused deferred" if reused else "new detected", flush=True)


def verification():
    for label in ("up", "down"):
        Path(label).touch()
    borg("init", "-e", "repokey-blake2", target)
    Path("volumes").mkdir()
    Path("manifest.json").write_text("{}")
    for i in range(32):
        Path(f"volumes/{i}").write_bytes(os.urandom(8 * 2**20))
    prior = segments()
    for point in ("base", "unchanged", "changed"):
        if point == "changed":
            last = borg("list", "--short", target + "::base").decode().splitlines()[-1]
            assert last.startswith("volumes/")
            Path(last).write_bytes(os.urandom(8 * 2**20))
        before = counts()
        start = time.monotonic()
        stats = json.loads(borg("create", "--json", target + "::" + point, "manifest.json", "volumes"))
        print(point, "create seconds", round(time.monotonic()-start, 3),
              "unique bytes", stats["archive"]["stats"]["deduplicated_size"],
              "up/down", [b-a for a,b in zip(before, counts())], flush=True)
        if point == "base":
            # Keep initial files, including those containing the reused chunks.
            original = segments() - prior
            read(point)
            continue
        results = {None: [], "base": []}
        for i in range(3):
            for base in ([None, "base"] if i % 2 == 0 else ["base", None]):
                results[base].append(read(point, base))
        for base, values in results.items():
            print(point, "incremental" if base else "full", "median wall/cpu, read/reuse, up/down",
                  [round(statistics.median(v), 3) for v in zip(*values)], flush=True)
        if point == "unchanged":
            old = segments()
    read("changed", "missing", fail=True)
    corrupt(segments() - old, False)
    # A changed file might share an old segment with reused data. Select a
    # segment known to contain a reused file by keeping the bulk unchanged.
    corrupt(original, True)
    print("peak child KiB (Linux)", resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)


def retention():
    # One capture per UTC day. Compare at the same end date before any compact.
    for period in (1, 7, 28):
        repo = "days-" + str(period)
        borg("init", "-e", "repokey-blake2", repo)
        peak = 0
        cost = 0
        for day in range(1, 29):
            date = datetime.date(2026, 1, day).isoformat()
            Path("sentinel").write_text(str(day))
            borg("create", "--timestamp", date + "T12:00:00", repo + "::day-" + str(day), "sentinel")
            peak = max(peak, min(day - 1 - (day - 1) % period, 7) + (day - 1) % period + 1)
            if day % period == 0:
                start = time.monotonic()
                borg("prune", "--keep-daily=7", repo)
                cost += time.monotonic() - start
                current = set(borg("list", "--short", repo).decode().splitlines())
                assert current == {f"day-{n}" for n in range(max(1, day-6), day+1)}
        print("interval days", period, "peak points", peak, "prune seconds", round(cost, 3), flush=True)


if __name__ == "__main__":
    if sys.argv[1] == "--transport":
        sys.exit(transport())
    if sys.argv[2:] not in ([], ['--verification-only']):
        raise SystemExit('expected READER [--verification-only]')
    script = str(Path(__file__).resolve())
    reader = str(Path(sys.argv[1]).resolve(strict=True))
    with tempfile.TemporaryDirectory() as tmp:
        os.chdir(tmp)
        env = dict(PATH=os.environ["PATH"], HOME=tmp, BORG_BASE_DIR=tmp,
                   TZ="UTC", BORG_PASSPHRASE=secrets.token_hex(32))
        assert borg("--version").strip() == b"borg 1.4.5"
        target = "ssh://fixture.invalid" + tmp + "/repo"
        env["BORG_RSH"] = shlex.join([sys.executable, "-ISB", script, "--transport"])
        verification()
        if not sys.argv[2:]:
            retention()
