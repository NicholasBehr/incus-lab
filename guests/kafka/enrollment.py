"""One bounded Tailscale-only exchange per tagged peer. Never accept an account name."""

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
    who = json.loads(
        subprocess.check_output(
            ["tailscale", "whois", "--json", f"{ip}:{port}"], timeout=5
        )
    )
    node = who["Node"]
    roles = {
        "tag:kafka-reader",
        "tag:kafka-publisher",
        "tag:github-release",
    }.intersection(node.get("Tags") or [])
    if not node.get("StableID") or ipaddress.ip_address(ip) not in [
        ipaddress.ip_interface(a).ip for a in node["Addresses"]
    ]:
        raise ValueError("unauthorized")
    reader = hashlib.sha256(node["StableID"].encode()).hexdigest()[:32]
    conn.settimeout(4)
    old = conn.recv(1)
    if old == b"P":
        # Administrative access requires a human identity and an explicit
        # Tailscale application grant on this broker, even with TCP access.
        if (
            node.get("Tags")
            or not who.get("UserProfile", {}).get("LoginName")
            or {"edit": True}
            not in (who.get("CapMap") or {}).get("incus-lab.net/kafka-policy", [])
        ):
            raise ValueError("admin grant required")
        line = conn.makefile("rb").readline(4096)
        if not line.endswith(b"\n"):
            raise ValueError("invalid policy request")
        result = subprocess.run(
            ["kafka-enroll", "policy"],
            input=line,
            stdout=subprocess.PIPE,
            check=True,
            timeout=40,
        )
        conn.sendall(result.stdout)
        return
    if len(roles) != 1:
        raise ValueError("one role required")
    role = roles.pop()
    ephemeral = role == "tag:github-release"
    if old not in ((b"G",) if ephemeral else (b"-", b"a", b"b")):
        raise ValueError("invalid slot")
    new, prior = ("b", "a") if old == b"a" else ("a", "b")
    if ephemeral:
        prefix = "github-release-"
    elif role == "tag:kafka-publisher":
        # Preserve the existing host's alternating slots on the first rotation.
        prefix = (
            "incus-lab-"
            if node["Name"].split(".")[0] == "incus-lab"
            else f"publish-{reader}-"
        )
    else:
        prefix = f"observe-{reader}-"
    secret = secrets.token_hex(32).encode()
    host = Path("/persist/kafka/hostname").read_text().strip()
    retire = new
    try:
        applied = subprocess.run(
            ["kafka-enroll", "apply", prefix + new, host],
            input=secret,
            stdout=subprocess.PIPE,
            timeout=45,
            check=True,
        )
        policy = applied.stdout.strip()
        conn.sendall(
            b" ".join([(prefix + new).encode(), secret] + ([policy] if policy else []))
            + b"\n"
        )
        conn.settimeout(50 if ephemeral else 150)
        if conn.recv(1) == b"+" and not ephemeral:
            retire = prior
    finally:
        # There is one serialized release lease. Disconnect, timeout and
        # acknowledgement all retire it. Restart before serving on failure.
        try:
            subprocess.run(
                ["kafka-enroll", "revoke", prefix + retire], check=True, timeout=45
            )
        except (OSError, subprocess.SubprocessError):
            raise SystemExit("Credential retirement failed") from None
    conn.sendall(b"+")


if __name__ == "__main__":
    # Never fall back to a wildcard listener if the tunnel disappears.
    interface = sys.argv[1]
    while not Path("/sys/class/net", interface).exists():
        time.sleep(2)
    index = socket.if_nametoindex(interface)
    with socket.socket() as server:
        server.setsockopt(
            socket.SOL_SOCKET, socket.SO_BINDTODEVICE, sys.argv[1].encode() + b"\0"
        )
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(("0.0.0.0", 9094))
        server.listen(8)
        # Bootstrap can take several seconds to initialize KRaft and Serve.
        # Queue the first caller, but issue nothing before cleaning up leases.
        while not Path("/persist/kafka/hostname").exists():
            if socket.if_nametoindex(interface) != index:
                sys.exit(1)
            time.sleep(1)
        subprocess.run(["kafka-enroll", "retire-github"], check=True, timeout=60)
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
                    print("Kafka enrollment denied or interrupted", file=sys.stderr)
            time.sleep(1)
