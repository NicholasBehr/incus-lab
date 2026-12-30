"""Compare guest releases against a Git revision, one NixOS evaluation at a time."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


def version(text):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\n?", text):
        raise ValueError(f"expected stable MAJOR.MINOR.PATCH, got {text!r}")
    parts = tuple(map(int, text.split(".")))
    if max(parts) >= 2**64:
        raise ValueError("version component exceeds u64")
    return parts


def evaluate(root, guest):
    return json.loads(subprocess.check_output([
        "nix", "eval", "--no-update-lock-file", "--json",
        f"path:{root}#lib.guestReleases.{guest}",
    ]))


def compare(base, head, graphs=None):
    def release(root, guest):
        return evaluate(root, guest) if graphs is None else graphs[root][guest]

    errors, releases = [], []
    for directory in sorted((head / "guests").iterdir()):
        if not directory.is_dir():
            continue
        guest = directory.name
        if not re.fullmatch("[a-z][a-z0-9-]*", guest):
            raise ValueError(f"invalid guest name {guest}")
        path = directory / "VERSION"
        previous = base / "guests" / guest / "VERSION"
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"{guest}: expected a regular VERSION file")
        current = version(path.read_bytes().decode())
        old = version(previous.read_bytes().decode()) if previous.exists() else None
        if old and current < old:
            errors.append(f"{guest}: version decreased")
            continue
        if old == current:
            before = release(base, guest)
            after = release(head, guest)
            changed = [
                key for key in sorted(before.keys() | after.keys())
                if key not in before or key not in after or before[key] != after[key]
            ]
            if not changed:
                continue
            print(f"{guest}: changed {', '.join(changed)}")
            errors.append(f"{guest}: bump {path.relative_to(head)}")
            continue
        release(head, guest)
        print(f"{guest}: release {'.'.join(map(str, current))}")
        releases.append(guest)
    if errors:
        raise SystemExit("\n".join(errors))
    return releases


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", nargs="?", default="origin/main")
    parser.add_argument("--head", type=Path, default=Path.cwd())
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        with subprocess.Popen(["git", "archive", args.base], stdout=subprocess.PIPE) as archive:
            subprocess.run(["tar", "-xC", tmp], stdin=archive.stdout, check=True)
            if archive.wait():
                raise SystemExit("cannot export base revision")
        guests = compare(Path(tmp), args.head.resolve())
    if "GITHUB_OUTPUT" in os.environ:
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            print("guests=" + json.dumps(guests), file=output)


if __name__ == "__main__":
    main()
