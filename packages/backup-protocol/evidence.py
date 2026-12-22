"""Portable signed inventory copies. No vault contents or credential files."""
import os
from pathlib import Path
import tempfile

from maintenance import digest, history
from protocol import decode, hexid, receipt, require, save


def state(cfg, sid):
    return Path.home() / ".local/state/backup-admin" / cfg["trust"]["host"] / hexid(sid, 32)


def check(cfg, sid, root):
    trust = cfg["trust"]
    record = decode((root / "receipt.json").read_bytes())
    proof = receipt(record, trust, record["message"]["body"]["request"]["name"])
    latest, head = history(root, trust, sid)
    require(latest and latest["repository"] == proof["repository"]
            and latest["item"] == proof["item"] and latest["profile"] == digest(cfg)
            and latest["writer"] == digest(proof["request"]["writer"])
            and proof["request"]["id"] == sid, "audit and enrollment identity differ")
    return head


def copy(cfg, sid, folder, importing, expected=None):
    local = state(cfg, sid)
    source, target = (folder, local) if importing else (local, folder)
    require(not target.exists(), "Destination exists. Use a fresh destination.")
    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
        stage = Path(tmp) / "records"
        stage.mkdir(mode=0o700)
        for file in [source / "receipt.json", *sorted(source.glob("audit-*.json"))]:
            require(file.is_file() and not file.is_symlink(), "missing or linked evidence file")
            save(stage / file.name, decode(file.read_bytes()))
        head = check(cfg, sid, stage)
        require(head == check(cfg, sid, source), "source changed while copying")
        if importing:
            require(head == hexid(expected), "wrong independent audit digest")
        require(not target.exists(), "destination changed")
        stage.rename(target)
        fd = os.open(target.parent, os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    require(check(cfg, sid, target) == head, "evidence readback failed")
    print("Verified signed evidence", target)
    print("Keep this digest independently", head)
