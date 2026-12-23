"""Generate an unsigned manifest. Sign only after independently checking the build."""

import hashlib
import json
import pathlib
import re
import sys
import tarfile

testing = sys.argv[1:2] == ["--test"]
revision, artifact = sys.argv[2:] if testing else sys.argv[1:]
if not re.fullmatch(r"[0-9a-f]{40}(?:[0-9a-f]{24})?", revision):
    raise SystemExit("expected a full revision")
path = pathlib.Path(artifact)
size = path.stat().st_size
if not 0 < size < 2**31:
    raise SystemExit("installer exceeds the single release asset limit")
# Refuse to label an arbitrary development or serial-console build as
# the reviewed production release. This check supplements signature review.
with tarfile.open(path, mode="r:") as archive:
    members = archive.getmembers()
    if [m.name for m in members] != ["bzImage", "initrd.gz", "cmdline"] or any(
        not m.isfile() or m.size == 0 for m in members
    ):
        raise SystemExit("unexpected installer layout")
    if members[-1].size > 4096:
        raise SystemExit("oversized kernel command line")
    args = archive.extractfile(members[-1]).read().decode("ascii").split()
    purpose = "test" if testing else "pilot"
    if [a for a in args if a.startswith("incus.release=")] != [f"incus.release={purpose}-{revision}"]:
        raise SystemExit("installer purpose or revision mismatch")
with path.open("rb") as source:
    digest = hashlib.file_digest(source, "sha256").hexdigest()
print(
    json.dumps(
        {
            "host": "incus-cloud",
            "architecture": "x86_64-linux",
            "revision": revision,
            "bytes": size,
            "sha256": digest,
        },
        indent=2,
    )
)
