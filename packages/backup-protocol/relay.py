"""Unprivileged Tailscale SSH admin command. Only relay an active host wizard."""
import os
import re
import select
import socket
import sys


def relay():
    if sys.argv[1:] == ["--list"]:
        # Do not connect to the one-shot listener while listing it.
        try:
            with os.scandir("/run/backup-enroll") as entries:
                import stat
                for entry in entries:
                    if re.fullmatch("[A-Za-z0-9_][A-Za-z0-9_-]{0,62}",entry.name) and stat.S_ISSOCK(entry.stat(follow_symlinks=False).st_mode):
                        print(entry.name)
        except FileNotFoundError:
            pass
        return
    service = sys.argv[1] if len(sys.argv) == 2 else ""
    if not re.fullmatch("[A-Za-z0-9_][A-Za-z0-9_-]{0,62}", service):
        raise SystemExit(2)
    with socket.socket(socket.AF_UNIX) as connection:
        connection.connect("/run/backup-enroll/" + service)
        remaining = 2 * 1024 * 1024
        while remaining > 0:
            ready, _, _ = select.select([0, connection], [], [], 86500)
            if not ready:
                break
            for fd in ready:
                data = os.read(0, 16384) if fd == 0 else connection.recv(16384)
                if not data:
                    return
                remaining -= len(data)
                if fd == 0:
                    connection.sendall(data)
                else:
                    sys.stdout.buffer.write(data)
                    sys.stdout.buffer.flush()


try:
    relay()
except OSError:
    sys.exit("No matching host enrollment session")
