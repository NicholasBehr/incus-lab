"""Inside a disposable Debian lab VM only. Destroys its one 10 GB disk."""

import os
from pathlib import Path
import pty
import secrets
import select
import subprocess
import sys


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def interact(disk, name, confirm):
    password = secrets.token_hex(24).encode()
    pid, fd = pty.fork()
    if not pid:
        os.execl("./gateway-install", "gateway-install")

    def expect(pattern):
        data = b""
        while pattern not in data:
            require(select.select([fd], [], [], 40)[0], f"timeout waiting for {pattern!r}")
            chunk = os.read(fd, 4096)
            require(chunk, f"installer exited before {pattern!r}")
            data += chunk

    try:
        expect(b"Type INSTALL:")
        os.write(fd, b"INSTALL\n")
        expect(b"label):")
        os.write(fd, name.encode() + b"\n")
        for _ in range(2):
            expect(b"Password:")
            os.write(fd, password + b"\n")
        expect(b"to continue:")
        answer = f"ERASE {disk} {name or run('hostname')}" if confirm else "cancel"
        os.write(fd, answer.encode() + b"\n")
        expect(b"Kernel loaded" if confirm else b"cancelled")
        _, status = os.waitpid(pid, 0)
        require((status == 0) == confirm, "unexpected installer exit")
    finally:
        os.close(fd)


if __name__ == "__main__":
    _, instance, disk, name = sys.argv
    require(instance.startswith("gw-") and run("hostname") == instance, "wrong guest")
    require(Path("/etc/debian_version").read_text().startswith("13."), "wrong OS")
    require(disk in ("/dev/sda", "/dev/vda"), "wrong bus")
    require(run("findmnt", "-no", "SOURCE", "/") == disk + "2", "unexpected root")
    size = int(run("lsblk", "-bndo", "SIZE", disk))
    require(10_000_000_000 <= size < 10_001_000_000, "wrong disk size")
    require(run("nproc") == "1" and run("swapon", "--show") == "", "check CPU or swap")
    os.chdir("/root/installer")
    summary = run("./gateway-install", "--check")
    require(f"Default hostname: {instance}" in summary, "missing hostname default")
    require("MACAddress=" in summary and "Group=42" in summary, "no WAN selected")
    print(summary, flush=True)
    params = Path("params")
    original = params.read_bytes()
    try:
        params.write_bytes(original + b"corrupted")
        result = subprocess.run(["./gateway-install", "--check"], capture_output=True)
        require(result.returncode and b"params: FAILED" in result.stdout, "checksum failure expected")
    finally:
        params.write_bytes(original)
    invalid = subprocess.run(["./gateway-install"], input=b"INSTALL\nbad.name\n", capture_output=True)
    require(invalid.returncode and b"invalid hostname" in invalid.stderr, "invalid name accepted")
    interact(disk, "", False)
    require(not Path("/.gateway-install").exists(), "unexpected staging after cancel")
    require(run("cat", "/sys/kernel/kexec_loaded") == "0", "unexpected kernel loaded")
    print("Safeguards passed, starting installation", flush=True)
    interact(disk, "" if name == instance else name, True)
