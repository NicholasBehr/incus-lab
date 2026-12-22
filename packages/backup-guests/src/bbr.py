"""Open just the enrolled SSH connection with BBR and hand its fd to OpenSSH."""
import os
import socket
import sys

host, port = sys.argv[1:]
if host != os.environ["INCUS_BACKUP_BBR_HOST"] or port != "23":
    sys.exit("Unexpected backup SSH destination")
with socket.socket() as connection:
    connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_CONGESTION, b"bbr")
    connection.settimeout(15)
    connection.connect((host, 23))
    connection.settimeout(None)
    algorithm = connection.getsockopt(socket.IPPROTO_TCP, socket.TCP_CONGESTION, 32)
    if algorithm.rstrip(b"\0") != b"bbr":
        sys.exit("BBR unavailable on the backup socket")
    with socket.socket(fileno=1) as channel:
        socket.send_fds(channel, [b"\0"], [connection.fileno()])
