"""After the synthetic loss drill, prove missing audit history blocks a fleet plan."""

import json
import os
import runpy
import shutil
from pathlib import Path


def main():
    fixture = runpy.run_path(str(Path(__file__).with_name("hostlab-bootstrap.py")))
    admin, run, terminal = (fixture[k] for k in ("admin", "run", "Terminal"))
    host = "backup-guests-lab"
    assert os.geteuid() == 0 and run("hostname", "-s") == host
    assert Path("/etc/incus-backup-synthetic-host-lab").exists()
    assert len(list((admin / "vault").iterdir())) == 4
    directory = admin / ".config/backup-admin"
    inventory = directory / "fleet.json"
    placements = {"hostlab-restore-" + role: host for role in ("container", "sibling", "virtual-machine")}
    placements["unprotected"] = host
    with inventory.open("x") as out:
        json.dump(dict(version=1, placements=placements, hosts=[dict(
            host=host, aliases=["lab"], profile="profile.json",
            machineId=Path("/etc/machine-id").read_text().strip())]), out)
    run("chown", "admin", inventory)

    def start(*args):
        return terminal("runuser", "-u", "admin", "--", admin / "start", shutil.which("deploy"), *args)

    escrow = start("hosts", "escrow")
    escrow.read(b"[y/N]")
    escrow.answer("y")
    escrow.finish()
    plan = start("host", "recover", "lab", "--plan")
    try:
        plan.finish()
    except RuntimeError:
        assert plan.proc.returncode != 0
        text = plan.buffer.decode()
        assert text.count("  Archive    ") == 4, text[-750:]
        assert "BLOCKED  unprotected" in text
        assert "ambiguous or missing placement for hostlab-restore-container" in text
        assert text.count("UNCONFIRMED") == 4
        print("Four pairs checked, missing evidence, reused name and unprotected placement blocked")
    else:
        raise AssertionError("Incomplete fleet inventory was accepted")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions must be enabled")
    main()
