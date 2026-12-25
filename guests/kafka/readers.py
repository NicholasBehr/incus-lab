"""One bounded Tailscale-only exchange per reader. Never accept an account name."""

import hashlib
import ipaddress
import json
import secrets
import socket
import subprocess
import sys
import time
from pathlib import Path


def issue(conn, peer):
    ip, port = peer
    node = json.loads(
        subprocess.check_output(
            ["tailscale", "whois", "--json", f"{ip}:{port}"], timeout=5
        )
    )["Node"]
    if (
        "tag:kafka-reader" not in (node.get("Tags") or [])
        or not node.get("StableID")
        or ipaddress.ip_address(ip)
        not in [ipaddress.ip_interface(a).ip for a in node["Addresses"]]
    ):
        raise ValueError("unauthorized")
    reader = hashlib.sha256(node["StableID"].encode()).hexdigest()[:32]
    conn.settimeout(4)
    old = conn.recv(1)
    if old not in (b"-", b"a", b"b"):
        raise ValueError("invalid slot")
    new, prior = ("b", "a") if old == b"a" else ("a", "b")
    prefix = f"observe-{reader}-"
    secret = secrets.token_hex(32).encode()
    host = Path("/persist/kafka/hostname").read_text().strip()
    subprocess.run(
        ["kafka-enroll", "apply", prefix + new, host],
        input=secret,
        timeout=45,
        check=True,
    )
    retire = new
    try:
        conn.sendall((prefix + new).encode() + b" " + secret + b"\n")
        conn.settimeout(110)
        if conn.recv(1) == b"+":
            retire = prior
    finally:
        subprocess.run(
            ["kafka-enroll", "revoke", prefix + retire], check=True, timeout=45
        )
    conn.sendall(b"+")


if __name__ == "__main__":
    # Never fall back to a wildcard listener if the tunnel disappears.
    interface = sys.argv[1]
    while (
        not Path("/sys/class/net", interface).exists()
        or not Path("/persist/kafka/hostname").exists()
    ):
        time.sleep(2)
    index = socket.if_nametoindex(interface)
    with socket.socket() as server:
        server.setsockopt(
            socket.SOL_SOCKET, socket.SO_BINDTODEVICE, sys.argv[1].encode() + b"\0"
        )
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(("0.0.0.0", 9094))
        server.listen(8)
        server.settimeout(10)
        while socket.if_nametoindex(interface) == index:
            try:
                conn, peer = server.accept()
            except TimeoutError:
                continue
            with conn:
                try:
                    issue(conn, peer)
                except (
                    OSError,
                    ValueError,
                    KeyError,
                    TypeError,
                    subprocess.SubprocessError,
                ):
                    print(
                        "Kafka reader enrollment denied or interrupted", file=sys.stderr
                    )
            time.sleep(1)
