"""Workstation only. Edit one reviewed forced command under a provider-side lock."""
import os
from pathlib import Path
import tempfile

from protocol import Refused, basename, known, public, require, run, ssh
from maintenance import revoked


def rule(req, key):
    return (f'restrict,command="borg-1.4 serve --append-only --restrict-to-repository '
            f'/home/borg/{basename(req)}" {public(key)}').encode()


def verify(data, req, key, work):
    path = work / "candidate.pub"
    path.write_text(public(key) + "\n")
    try:
        run([os.environ["BACKUP_ADMIN_BINARY"], "verify-entry", basename(req), path], data=data)
    except Refused:
        raise Refused("Expected exactly one restricted writer. Inspect port 23 and port 22 entries before retrying.") from None


def change(data, req, old, new, work):
    require(data.strip() and len(data) <= 1048576 and b"\0" not in data, "Unsafe authorization file")
    require(old != new, "Writer identity did not change")
    result = data
    if old and old.split()[1].encode() in data:
        verify(data, req, old, work)
        lines = data.splitlines(keepends=True)
        remain = [line for line in lines if line.rstrip(b"\r\n") != rule(req, old)]
        require(len(remain) + 1 == len(lines), "Old entry is not canonical. Review manually.")
        result = b"".join(remain)
    if old:
        revoked(result, old)
    if new:
        if new.split()[1].encode() not in result:
            revoked(result, new)
            result += (b"" if result.endswith(b"\n") else b"\n") + rule(req, new) + b"\n"
        verify(result, req, new, work)
    require(result.strip(), "Refusing to remove the last login")
    return result


def update(cfg, req, work, approve, *, old=None, new=None):
    trust = cfg["trust"]
    require(req["trust"] == trust and all(k not in (cfg["storageKey"], *trust.values())
            for k in (old, new) if k), "Administrative identity cannot be a writer")
    pins = work / "storage"
    pins.write_text(known(trust, 23))
    transport = ssh(work / "storageKey.pub", pins, 23, agent=True)
    account = trust["storage"]
    def remote(command):
        return run(transport + [account, command], limit=1048576)

    def batch(commands):
        # Use the same identity and host pins for SFTP. -P is SFTP's port flag.
        args = ["sftp", "-b", "-", "-F", "/dev/null", "-P", "23", *transport[6:], account]
        run(args, data=commands.encode())

    path = ".ssh/authorized_keys"
    require(remote("pwd").strip() == b"/home", "Unexpected Storage Box root")
    before = remote("cat " + path)
    after = change(before, req, old, new, work)
    if after != before:
        print("Storage Box", account, " • ", basename(req))
        if old:
            print("Remove", rule(req, old).decode())
        if new:
            print("Install", rule(req, new).decode())
        approve("No other key editors active? Apply this restricted writer change on port 23?")
        lock = ".ssh/backup-console.lock"
        try:
            batch(f"mkdir {lock}\n")
        except Refused:
            raise Refused(f"Could not acquire {lock}. Check SFTP access and any interrupted editor.") from None
        temp = lock + "/candidate"
        try:
            # No truncate-in-place fallback. Require a server supporting atomic
            # overwrite via OpenSSH's posix-rename extension.
            with tempfile.TemporaryDirectory() as directory:
                local = Path(directory) / "keys"
                local.write_bytes(after)
                escaped = str(local).replace("\\", "\\\\").replace('"', '\\"')
                require("\n" not in escaped and "\r" not in escaped, "Invalid temporary directory")
                batch(f'put "{escaped}" {temp}\nchmod 600 {temp}\n')
            require(remote("cat " + temp) == after and remote("cat " + path) == before,
                    "Storage authorization changed during review. No replacement attempted.")
            batch(f"rename {temp} {path}\n")
            require(remote("cat " + path) == after, "Authorization readback differs. Inspect before retrying.")
        except Refused as exc:
            raise Refused(f"{exc} Inspect {path} before retrying. No automatic rollback.") from None
        finally:
            batch(f"-rm {temp}\nrmdir {lock}\n")
        print("Verified the complete authorization file using a fresh administrator connection.")
    else:
        print("Writer authorization already matches. No file change.")
