"""Destructive rehearsal on one private, newly generated local repository only."""
import os
import secrets
import shutil
import tempfile
from pathlib import Path
import time

from maintenance import DAY, blockers, compare, digest
from protocol import Refused, borg, encode, inventory, require


def rehearse():
    with tempfile.TemporaryDirectory(prefix="backup-maintenance-") as tmp:
        root = Path(tmp)
        repo = root / "fixture"
        target = str(repo)
        password = secrets.token_hex(32)

        def call(*args, **options):
            return borg(root / "client", None, password, *args, **options)

        def size():
            return sum(p.stat().st_size for p in (repo / "data").glob("*/*"))

        call("init", "--encryption=repokey-blake2", target)
        image, kept, removed = (secrets.token_bytes(n) for n in (8192, 16384, 1048576))
        for name, payload in (("image", image), ("current", kept), ("old", removed)):
            call("create", target + "::" + name, "-", data=payload)
        identity, before = inventory(call, target)
        now = int(time.time())
        previous = dict(repository=identity, item="test", profile="fixture", writer="test",
                        time=now, transaction=1, archives=before, revoked=False,
                        review=dict(remove=[], hold=[], drill=now, full_check=now,
                                    free_bytes=2, reserve_bytes=1))
        # Keep the pre-deletion index/config and segment boundary independently.
        copy = root / "rollback"
        shutil.copytree(repo, copy, ignore=shutil.ignore_patterns("data"))
        segments = [p.relative_to(repo) for p in (repo / "data").glob("*/*")]
        call("delete", target + "::old")
        _, after = inventory(call, target, identity)
        row = dict(previous, transaction=2, archives=after, last_loss=now)
        require("unexplained loss" in compare(previous, row)[1], "unexpected loss accepted")
        # Recover the old manifest from the surviving, uncompacted segments.
        for segment in segments:
            (copy / segment).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(repo / segment, copy / segment)
        restored = borg(root / "fresh", None, password, "extract", "--stdout",
                        str(copy) + "::old", limit=len(removed))
        require(restored == removed, "isolated rollback failed")
        print("Rollback         unexplained removal blocked, isolated old bytes recovered")
        # Exercise a hypothetical prior approval and advance only the test clock.
        previous["review"]["remove"] = [before["old"]]
        require(compare(previous, row) == (["old"], []) and blockers(row, now),
                "grace period not enforced")
        future = now + 31 * DAY
        require(not blockers(row, future), "unexpected maintenance hold")
        require(after == {k: before[k] for k in ("image", "current")}, "incorrect survivors")
        plan = digest([identity, after])
        print("Local fixture   ", identity, flush=True)
        print("Reclaim plan    ", plan, flush=True)
        if input("Compact this temporary local fixture? [y/N] > ").strip().lower() not in ("y", "yes"):
            raise SystemExit("Rehearsal cancelled. Temporary fixture discarded.")
        call("check", "--verify-data", target)
        require(digest(inventory(call, target, identity)) == plan, "changed compact plan")
        start = size()
        helper = os.environ.get("BACKUP_ADMIN_COMPACT")
        if helper:
            try:
                call("compact", target, executable=helper, data=encode(dict(repository=identity, archives=before)))
            except Refused:
                pass
            else:
                raise RuntimeError("stale compact plan accepted")
            require(start == size(), "changed plan mutated fixture")
            call("compact", "--threshold", "0", target, executable=helper,
                 data=encode(dict(repository=identity, archives=after)))
        else:
            call("compact", "--threshold", "0", target)
        call("check", "--verify-data", target)
        require(inventory(call, target, identity)[1] == after and
                call("extract", "--stdout", target + "::image") == image and
                call("extract", "--stdout", target + "::current") == kept,
                "surviving identity or data changed")
        require(size() < start, "fixture reclaimed no space")
        print("Reclaimed       ", start - size(), "segment bytes. Both survivors verified.")
