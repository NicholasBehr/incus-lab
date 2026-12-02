"""Real offline peer discovery through the host boundary, using disposable keys.

Run in a disposable VM with headscale, tailscale, openssl, nft and ip on PATH.
The temporary control server replaces the Internet; no production credentials
or external tailnet are involved.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

PREFIX = "lab-discovery-"
processes = []
names = ["host", "control", "guest1", "guest2", "lanpeer"]
v6 = len(sys.argv) > 2 and sys.argv[2] == "ipv6"
lan_host = "2001:db8:1::1" if v6 else "192.168.10.1"
lan_control = "2001:db8:1::10" if v6 else "192.168.10.10"
lan_peer = "2001:db8:1::20" if v6 else "192.168.10.20"
public_control = "2001:db8:ffff::10" if v6 else "198.51.100.10"
gateway = "fd77:1ab0::1" if v6 else "10.77.0.1"
login_url = f"https://[{public_control}]:8444" if v6 else f"https://{public_control}:8444"


def addr(ns, dev, value, prefix):
    args = ["-6"] if v6 else []
    args += ["addr", "add", f"{value}/{prefix}", "dev", dev]
    if v6:
        args.append("nodad")
    ip(ns, *args)


def route(ns, *args):
    ip(ns, *(["-6"] if v6 else []), "route", *args)


def run(*args, **kwargs):
    result = subprocess.run(args, text=True, capture_output=True, **kwargs)
    if result.returncode:
        raise RuntimeError(f"{args[0]} failed: {result.stderr}")
    return result.stdout


def execute(ns, *args, **kwargs):
    return run("ip", "netns", "exec", PREFIX + ns, *args, **kwargs)


def ip(ns, *args):
    return run("ip", "-n", PREFIX + ns, *args)


def link(a, aname, b, bname):
    # Create both ends in their destination namespaces. The surrounding VM
    # may already own names such as eth1, and must never be modified here.
    ip(a, "link", "add", aname, "type", "veth", "peer", "name", bname,
       "netns", PREFIX + b)
    ip(a, "link", "set", aname, "up")
    ip(b, "link", "set", bname, "up")


with tempfile.TemporaryDirectory(prefix="tailscale-discovery-") as temp:
    root = Path(temp)
    try:
        for ns in names:
            run("ip", "netns", "add", PREFIX + ns)
            ip(ns, "link", "set", "lo", "up")
        link("host", "uplink", "control", "router")
        addr("host", "uplink", lan_host, 64 if v6 else 24)
        ip("control", "link", "add", "lan-switch", "type", "bridge")
        ip("control", "link", "set", "lan-switch", "up")
        ip("control", "link", "set", "router", "master", "lan-switch")
        addr("control", "lan-switch", lan_control, 64 if v6 else 24)
        link("control", "lan-port", "lanpeer", "eth-lan")
        ip("control", "link", "set", "lan-port", "master", "lan-switch")
        addr("lanpeer", "eth-lan", lan_peer, 64 if v6 else 24)
        route("lanpeer", "add", "default", "via", lan_control)
        route("lanpeer", "add", "fd77:1ab0::/64" if v6 else "10.77.0.0/24", "via", lan_host)
        addr("control", "lo", public_control, 128 if v6 else 32)
        route("host", "add", "default", "via", lan_control)
        ip("host", "link", "add", "incusbr0", "type", "bridge")
        ip("host", "link", "set", "incusbr0", "up")
        addr("host", "incusbr0", gateway, 64 if v6 else 24)
        for index in [1, 2]:
            ns = "guest" + str(index)
            link("host", "port" + str(index), ns, "eth" + str(index))
            ip("host", "link", "set", "port" + str(index), "master", "incusbr0")
            addr(ns, "eth" + str(index), f"fd77:1ab0::{index+1}" if v6 else f"10.77.0.{index+1}", 64 if v6 else 24)
            route(ns, "add", "default", "via", gateway)
        route("control", "add", "fd77:1ab0::/64" if v6 else "10.77.0.0/24", "via", lan_host)
        execute("host", "sysctl", "-qw", "net.ipv4.ip_forward=1", "net.ipv6.conf.all.forwarding=1")
        if "TEST_BRIDGE_NETFILTER" in os.environ:
            mode = os.environ["TEST_BRIDGE_NETFILTER"]
            assert mode in ["0", "1"]
            execute("host", "sysctl", "-qw", "net.bridge.bridge-nf-call-iptables=" + mode,
                    "net.bridge.bridge-nf-call-ip6tables=" + mode)
        execute("host", "nft", "-f", str(Path(sys.argv[1]).resolve()))
        run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=discovery-test", "-addext", "subjectAltName=IP:" + public_control,
            "-keyout", str(root / "server.key"), "-out", str(root / "server.crt"))
        config = {
            "server_url": login_url, "listen_addr": "[::]:8444" if v6 else "0.0.0.0:8444",
            "tls_cert_path": str(root / "server.crt"), "tls_key_path": str(root / "server.key"),
            "noise": {"private_key_path": str(root / "noise.key")},
            "unix_socket": str(root / "headscale.sock"), "unix_socket_permission": "0700",
            "prefixes": {"v4": "100.64.0.0/10", "v6": "fd7a:115c:a1e0::/48"},
            "database": {"type": "sqlite", "sqlite": {"path": str(root / "db.sqlite")}},
            "dns": {"magic_dns": False, "override_local_dns": False, "base_domain": "discovery.test"},
            "derp": {"urls": [], "auto_update_enabled": False, "server": {
                "enabled": True, "region_id": 999, "region_code": "test", "region_name": "test",
                "stun_listen_addr": f"[{public_control}]:3478" if v6 else f"{public_control}:3478",
                "ipv4": "" if v6 else public_control, "ipv6": public_control if v6 else "",
                "private_key_path": str(root / "derp.key"), "automatically_add_embedded_derp_region": True,
            }},
            "disable_check_updates": True,
        }
        config_path = root / "config.json"
        config_path.write_text(json.dumps(config))

        def spawn(ns, *args):
            log = open(root / (ns + ("-tailscale" if args[0] == "tailscaled" else "") + ".log"), "w")
            env = dict(os.environ, SSL_CERT_FILE=str(root / "server.crt"), TS_NO_LOGS_NO_SUPPORT="true")
            proc = subprocess.Popen(["ip", "netns", "exec", PREFIX + ns, *args], stdout=log, stderr=log, env=env)
            processes.append(proc)
            log.close()

        def headscale(*args):
            return execute("control", "headscale", "--config", str(config_path), *args)

        spawn("control", "headscale", "--config", str(config_path), "serve")
        for _ in range(100):
            if (root / "headscale.sock").exists():
                break
            if processes[-1].poll() is not None:
                raise RuntimeError((root / "control.log").read_text())
            time.sleep(0.1)
        user = json.loads(headscale("users", "create", "test", "--output", "json"))
        key = json.loads(headscale("preauthkeys", "create", "--user", str(user["id"]), "--reusable", "--expiration", "1h", "--output", "json"))["key"]
        for ns in ["host", "guest1", "guest2", "lanpeer"]:
            spawn(ns, "tailscaled", "--state=" + str(root / (ns + ".state")),
                  "--socket=" + str(root / (ns + ".sock")), "--port=41641")
            for _ in range(100):
                if (root / (ns + ".sock")).exists():
                    break
                time.sleep(0.1)
            execute(ns, "tailscale", "--socket=" + str(root / (ns + ".sock")), "up",
                    "--login-server=" + login_url, "--auth-key=" + key,
                    "--hostname=" + ns, "--accept-dns=false", "--accept-routes=false", "--netfilter-mode=off",
                    timeout=30)

        def ts(ns, *args):
            return execute(ns, "tailscale", "--socket=" + str(root / (ns + ".sock")), *args, timeout=30)

        for ns in ["host", "guest1", "guest2", "lanpeer"]:
            for _ in range(100):
                if len(json.loads(ts(ns, "status", "--json")).get("Peer", {})) == 3:
                    break
                time.sleep(0.1)
            else:
                raise RuntimeError("peer map did not converge for " + ns)
        ips = {ns: ts(ns, "ip", "-4").strip() for ns in ["host", "guest1", "guest2", "lanpeer"]}
        for src, dst in [("host", "guest1"), ("guest1", "host"), ("guest1", "guest2"), ("host", "lanpeer"), ("guest1", "lanpeer")]:
            # The status peer map can precede installation in the WireGuard
            # engine. Wait only for that explicit transient, not failed probes.
            for attempt in range(40):
                try:
                    output = ts(src, "ping", "--timeout=2s", "--c=10", "--until-direct=true", ips[dst])
                    break
                except RuntimeError as error:
                    if "unknown peer" not in str(error) or attempt == 39:
                        raise
                    time.sleep(0.25)
            assert "via DERP" not in output.splitlines()[-1] and " via " in output, output
            if dst == "lanpeer":
                assert lan_peer in output.splitlines()[-1], output
            print(f"PASS real Tailscale discovery/direct path {src} -> {dst}", flush=True)
        print("PASS Tailscale works on " + ("IPv6-only" if v6 else "IPv4-only") + " underlay", flush=True)
    except Exception:
        for log in root.glob("*.log"):
            if log.exists():
                # Daemon logs contain ephemeral public node identifiers, never
                # export state files or the temporary authentication key.
                print(log.name + " tail:\n" + "\n".join(log.read_text().splitlines()[-15:]), file=sys.stderr)
        raise
    finally:
        for proc in reversed(processes):
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        for ns in reversed(names):
            subprocess.run(["ip", "netns", "del", PREFIX + ns], capture_output=True)
