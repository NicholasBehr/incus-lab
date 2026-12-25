"""Keep service tooling in Rust. Run against the exported CI source tree."""

import hashlib
from pathlib import Path
import re
import sys

# Existing Borg 1.x Python API adapters. Removing a file is always allowed.
# Review an adapter change together with the associated recovery tests.
BORG = {
    "packages/backup-admin/borg_compact.py": "48c8e1bda4ad8c8800593d389d94db3bbdb1cf771c0c33c4ad5014d0582bc7e9",
    "packages/backup-guests/src/borg_manifest.py": "02a905e079a1192585e71beee584f2c22521ae1eeae50564e8d122c2f1974a11",
    "packages/backup-guests/src/borg_progress.py": "f8765924ba89de1d83b78f04e31056ad1ff2bc06061e00016429579e1833ec44",
    "packages/backup-guests/src/borg_read.py": "d92b66c8673ecf428211b1444bcd325aaa9db649921fc2cbfac572fb59b4cefa",
    "packages/backup-guests/src/borg_recovery.py": "ae25421893acf57cc7baa5540884883fea44d00e8b3a0e33d39f84a76047f340",
    "packages/backup-guests/src/borg_remove.py": "cae90c0d1ea6627cc3a3d9f66313822ae4b7db7d98611cd6640d0fed75381833",
    "packages/backup-guests/src/borg_worker.py": "9336889da261a8c45742279fb9ee802de4378cac0dc3ba7c9d886eb47f3994fc",
}
START = re.compile(
    rb"(?m)^[ \t]*(?:#![^\n]*\bpython[\d.]*\b|[^\n]*\bpython[\d.]*\s+(?:-[a-zA-Z]*c\b|(?:-\s+)?<<))"
)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def violations(root):
    for directory in (
        "guests",
        "hosts",
        "modules",
        "packages",
        "lib",
        "scripts",
        "tools",
    ):
        for path in (root / directory).rglob("*"):
            key = path.relative_to(root)
            if "tests" in key.parts or not path.is_file():
                continue
            if path.suffix in (".py", ".pyw", ".pyz"):
                if BORG.get(str(key)) != digest(path.read_bytes()):
                    yield key
                continue
            if path.suffix not in ("", ".sh", ".nix", ".rs"):
                continue
            data = path.read_bytes()
            if START.search(data):
                yield key


if __name__ == "__main__":
    failures = sorted(set(violations(Path(sys.argv[1]))))
    if failures:
        sys.exit(
            "Use Rust for permanent tooling. Review Python in "
            + ", ".join(map(str, failures))
        )
