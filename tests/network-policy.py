"""Exercise the generated host rules in isolated namespaces, without Internet access.

Usage: python3 network-policy.py /path/to/generated-rules.nft
Requires root, iproute2, nftables, and Python; run only in a disposable VM.
"""
import os
import subprocess
import sys
from pathlib import Path

PREFIX = "lab-policy-"
processes = []


def run(*args):
    return subprocess.run(args, check=True, text=True, capture_output=True).stdout


def ip(ns, *args):
    return run("ip", "-n", PREFIX + ns, *args)


def execute(ns, *args):
    return run("ip", "netns", "exec", PREFIX + ns, *args)


def link(a, aname, b, bname):
    # Create both ends in their destination namespaces. The surrounding VM
    # may already own names such as eth1, and must never be modified here.
    ip(a, "link", "add", aname, "type", "veth", "peer", "name", bname,
       "netns", PREFIX + b)
    ip(a, "link", "set", aname, "up")
    ip(b, "link", "set", bname, "up")


def address(ns, dev, v4, v6):
    ip(ns, "addr", "add", v4, "dev", dev)
    ip(ns, "-6", "addr", "add", v6, "dev", dev, "nodad")


SERVER = '''
import socket,sys,threading
family=socket.AF_INET6 if ':' in sys.argv[1] else socket.AF_INET
sock=socket.socket(family, socket.SOCK_STREAM)
sock.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
sock.bind((sys.argv[1],int(sys.argv[2])))
sock.listen()
print('ready',flush=True)
while True:
    client,_=sock.accept()
    client.sendall(b'ok')
    client.close()
'''
UDP_SERVER = '''
import socket,sys
s=socket.socket(socket.AF_INET6 if ':' in sys.argv[1] else socket.AF_INET,socket.SOCK_DGRAM)
s.bind((sys.argv[1],int(sys.argv[2])))
print('ready',flush=True)
while True:
    data,addr=s.recvfrom(100)
    s.sendto(data,addr)
'''
CLIENT = '''
import socket,sys
addr,port,udp,mark=sys.argv[1:]
s=socket.socket(socket.AF_INET6 if ':' in addr else socket.AF_INET,socket.SOCK_DGRAM if udp=='yes' else socket.SOCK_STREAM)
s.settimeout(1)
if mark!='0': s.setsockopt(socket.SOL_SOCKET,socket.SO_MARK,int(mark))
if udp=='yes': s.bind(('::' if ':' in addr else '0.0.0.0',41641))
try:
    s.connect((addr,int(port)))
    if udp=='yes': s.send(b'ok')
    assert s.recv(2)==b'ok'
except (OSError,AssertionError): sys.exit(1)
'''


def serve(ns, addr, port=8080, udp=False):
    if udp and port == 8080:
        port = 41641
    proc = subprocess.Popen(
        ["ip", "netns", "exec", PREFIX + ns, sys.executable, "-u", "-c",
         UDP_SERVER if udp else SERVER, addr, str(port)],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    processes.append(proc)
    if proc.stdout.readline().strip() != "ready":
        raise RuntimeError(proc.stderr.read())


def check(label, ns, addr, allowed, port=8080, udp=False, mark=0):
    result = subprocess.run(
        ["ip", "netns", "exec", PREFIX + ns, sys.executable, "-c", CLIENT,
         addr, str(port), "yes" if udp else "no", str(mark)], capture_output=True,
    )
    assert (result.returncode == 0) == allowed, (label, result.stderr.decode())
    print("PASS", label, flush=True)


def multicast_denied(sender, sender_dev, receiver, receiver_dev, ipv6):
    group = "ff02::fb" if ipv6 else "224.0.0.251"
    listener = r"""
import socket,struct,sys,errno
v6=sys.argv[1]=='6'; group=sys.argv[2]; dev=sys.argv[3]
s=socket.socket(socket.AF_INET6 if v6 else socket.AF_INET,socket.SOCK_DGRAM)
index=socket.if_nametoindex(dev)
s.bind((group,5353,0,index) if v6 else (group,5353))
if v6:
    s.setsockopt(socket.IPPROTO_IPV6,socket.IPV6_JOIN_GROUP,socket.inet_pton(socket.AF_INET6,group)+struct.pack('@I',index))
else:
    s.setsockopt(socket.IPPROTO_IP,socket.IP_ADD_MEMBERSHIP,struct.pack('=4s4si',socket.inet_aton(group),bytes(4),index))
s.settimeout(1)
print('ready',flush=True)
try:
    s.recvfrom(1024)
    sys.exit(1)
except socket.timeout:
    pass
"""
    sender_code = r"""
import socket,struct,sys,errno
v6=sys.argv[1]=='6'; group=sys.argv[2]; dev=sys.argv[3]
s=socket.socket(socket.AF_INET6 if v6 else socket.AF_INET,socket.SOCK_DGRAM)
index=socket.if_nametoindex(dev)
if v6:
    s.setsockopt(socket.IPPROTO_IPV6,socket.IPV6_MULTICAST_IF,index)
    destination=(group,5353,0,index)
else:
    s.setsockopt(socket.IPPROTO_IP,socket.IP_MULTICAST_IF,struct.pack('=4s4si',bytes(4),bytes(4),index))
    destination=(group,5353)
try:
    s.sendto(b'denied-mdns',destination)
except OSError as error:
    if error.errno not in (errno.EPERM,errno.EACCES): raise
"""
    family = '6' if ipv6 else '4'
    proc = subprocess.Popen(["ip", "netns", "exec", PREFIX + receiver, sys.executable,
                             "-u", "-c", listener, family, group, receiver_dev],
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    processes.append(proc)
    assert proc.stdout.readline().strip() == "ready", proc.stderr.read()
    execute(sender, sys.executable, "-c", sender_code, family, group, sender_dev)
    assert proc.wait(timeout=3) == 0, "mDNS multicast escaped the boundary"
    print(f"PASS IPv{family} multicast mDNS denied {sender} -> {receiver}", flush=True)


names = ["host", "lan", "guest1", "guest2", "ha", "ha-peer", "tailnet"]
try:
    for ns in names:
        run("ip", "netns", "add", PREFIX + ns)
        ip(ns, "link", "set", "lo", "up")
    link("host", "uplink", "lan", "router")
    address("host", "uplink", "192.168.10.1/24", "2001:db8:1::1/64")
    address("lan", "router", "192.168.10.10/24", "2001:db8:1::10/64")
    address("lan", "lo", "198.51.100.10/32", "2001:db8:ffff::10/128")
    ip("lan", "addr", "add", "192.168.10.11/32", "dev", "lo")
    ip("host", "route", "add", "default", "via", "192.168.10.10")
    ip("host", "-6", "route", "add", "default", "via", "2001:db8:1::10")
    ip("host", "link", "add", "incusbr0", "type", "bridge")
    ip("host", "link", "set", "incusbr0", "up")
    address("host", "incusbr0", "10.77.0.1/24", "fd77:1ab0::1/64")
    for index in [1, 2]:
        ns = "guest" + str(index)
        link("host", "port" + str(index), ns, "eth" + str(index))
        ip("host", "link", "set", "port" + str(index), "master", "incusbr0")
        address(ns, "eth" + str(index), f"10.77.0.{index+1}/24", f"fd77:1ab0::{index+1}/64")
        ip(ns, "route", "add", "default", "via", "10.77.0.1")
        ip(ns, "-6", "route", "add", "default", "via", "fd77:1ab0::1")
    ip("lan", "route", "add", "10.77.0.0/24", "via", "192.168.10.1")
    ip("lan", "-6", "route", "add", "fd77:1ab0::/64", "via", "2001:db8:1::1")
    ip("host", "link", "add", "incusha0", "type", "bridge")
    ip("host", "link", "set", "incusha0", "up")
    address("host", "incusha0", "10.78.0.1/24", "fd78:1ab0::1/64")
    for index, ns in enumerate(["ha", "ha-peer"], 2):
        port = "ha-port" + str(index)
        link("host", port, ns, "eth0")
        ip("host", "link", "set", port, "master", "incusha0")
        address(ns, "eth0", f"10.78.0.{index}/24", f"fd78:1ab0::{index}/64")
        ip(ns, "route", "add", "default", "via", "10.78.0.1")
        ip(ns, "-6", "route", "add", "default", "via", "fd78:1ab0::1")
    ip("lan", "route", "add", "10.78.0.0/24", "via", "192.168.10.1")
    ip("lan", "-6", "route", "add", "fd78:1ab0::/64", "via", "2001:db8:1::1")
    link("host", "tailscale0", "tailnet", "tspeer")
    address("host", "tailscale0", "100.64.0.1/24", "fd7a:115c:a1e0::1/64")
    address("tailnet", "tspeer", "100.64.0.2/24", "fd7a:115c:a1e0::2/64")
    execute("host", "sysctl", "-qw", "net.ipv4.ip_forward=1", "net.ipv6.conf.all.forwarding=1")
    if "TEST_BRIDGE_NETFILTER" in os.environ:
        mode = os.environ["TEST_BRIDGE_NETFILTER"]
        assert mode in ["0", "1"]
        execute("host", "sysctl", "-qw", "net.bridge.bridge-nf-call-iptables=" + mode,
                "net.bridge.bridge-nf-call-ip6tables=" + mode)
    execute("host", "nft", "-f", str(Path(sys.argv[1]).resolve()))
    for ns, addresses in {
        "lan": ["192.168.10.10", "2001:db8:1::10", "198.51.100.10", "2001:db8:ffff::10"],
        "guest2": ["10.77.0.3", "fd77:1ab0::3"],
        "ha": ["10.78.0.2", "fd78:1ab0::2"],
        "ha-peer": ["10.78.0.3", "fd78:1ab0::3"],
        "tailnet": ["100.64.0.2", "fd7a:115c:a1e0::2"],
    }.items():
        for addr in addresses:
            serve(ns, addr)
            if ns in ["lan", "guest2"]:
                serve(ns, addr, udp=True)
                serve(ns, addr, 5353, udp=True)
    for addr in ["192.168.10.1", "2001:db8:1::1", "10.77.0.1", "fd77:1ab0::1", "100.64.0.1", "fd7a:115c:a1e0::1"]:
        serve("host", addr, 22)
    for family, lan, wan, guest, host, ts, tshost in [
        ("IPv4", "192.168.10.10", "198.51.100.10", "10.77.0.3", "10.77.0.1", "100.64.0.2", "100.64.0.1"),
        ("IPv6", "2001:db8:1::10", "2001:db8:ffff::10", "fd77:1ab0::3", "fd77:1ab0::1", "fd7a:115c:a1e0::2", "fd7a:115c:a1e0::1"),
    ]:
        check(family+" host WAN", "host", wan, True)
        check(family+" host LAN denied", "host", lan, False)
        check(family+" host tailnet", "host", ts, True)
        check(family+" marked direct transport", "host", lan, True, 41641, True, 0x80000)
        check(family+" guest WAN", "guest1", wan, True)
        for udp in (False, True):
            protocol = "UDP" if udp else "TCP"
            serve("lan", wan, 53, udp)
            serve("host", host, 53, udp)
            check(f"{family} public DNS {protocol}", "guest1", wan, True, 53, udp)
            check(f"{family} host DNS {protocol} denied", "guest1", host, False, 53, udp)
        check(family+" guest LAN denied", "guest1", lan, False)
        check(family+" guest host SSH denied", "guest1", host, False, 22)
        check(family+" same bridge denied", "guest1", guest, False)
        check(family+" same bridge transport", "guest1", guest, True, 41641, True)
        check(family+" guest LAN transport", "guest1", lan, True, 41641, True)
        check(family+" host LAN mDNS denied", "host", lan, False, 5353, True)
        check(family+" guest LAN mDNS denied", "guest1", lan, False, 5353, True)
        check(family+" same bridge mDNS denied", "guest1", guest, False, 5353, True)
        check(family+" tailnet host SSH", "tailnet", tshost, True, 22)
    check("LAN host SSH denied", "lan", "192.168.10.1", False, 22)
    check("IPv6 LAN host SSH denied", "lan", "2001:db8:1::1", False, 22)
    # The production-only bridge has exactly one additional IPv4/TCP route.
    for addr in ["192.168.10.10", "2001:db8:1::10", "198.51.100.10"]:
        serve("lan", addr, 7638)
    serve("lan", "192.168.10.11", 7638)
    serve("lan", "192.168.10.10", 6638)
    serve("lan", "192.168.10.10", 7638, udp=True)
    check("HA radio socket", "ha", "192.168.10.10", True, 7638)
    check("ordinary guest radio denied", "guest1", "192.168.10.10", False, 7638)
    check("host radio denied", "host", "192.168.10.10", False, 7638)
    check("HA other radio port denied", "ha", "192.168.10.10", False, 6638)
    check("HA other LAN address denied", "ha", "192.168.10.11", False, 7638)
    check("HA radio UDP denied", "ha", "192.168.10.10", False, 7638, udp=True)
    check("HA radio IPv6 denied", "ha", "2001:db8:1::10", False, 7638)
    for family, lan, wan, peer, ordinary in [
        ("IPv4", "192.168.10.10", "198.51.100.10", "10.78.0.3", "10.77.0.3"),
        ("IPv6", "2001:db8:1::10", "2001:db8:ffff::10", "fd78:1ab0::3", "fd77:1ab0::3"),
    ]:
        check(family+" HA WAN", "ha", wan, True)
        check(family+" HA other LAN port denied", "ha", lan, False)
        check(family+" HA same bridge denied", "ha", peer, False)
        check(family+" HA cross bridge denied", "ha", ordinary, False)
    check("ordinary guest to HA denied", "guest1", "10.78.0.2", False)
    check("LAN to HA denied", "lan", "10.78.0.2", False)
    ip("host", "-6", "route", "del", "default")
    check("IPv4 works without IPv6 uplink", "guest1", "198.51.100.10", True)
    ip("host", "-6", "route", "add", "default", "via", "2001:db8:1::10")
    ip("host", "route", "del", "default")
    check("IPv6 works without IPv4 uplink", "guest1", "2001:db8:ffff::10", True)
    ip("host", "route", "add", "default", "via", "192.168.10.10")
    for ipv6 in [False, True]:
        multicast_denied("host", "uplink", "lan", "router", ipv6)
        multicast_denied("guest1", "eth1", "guest2", "eth2", ipv6)
        multicast_denied("ha", "eth0", "ha-peer", "eth0", ipv6)
    # The policy must survive a reload without relying on old conntrack state.
    execute("host", "nft", "flush", "ruleset")
    execute("host", "nft", "-f", str(Path(sys.argv[1]).resolve()))
    check("reload preserves LAN denial", "host", "192.168.10.10", False)
    check("reload preserves HA radio", "ha", "192.168.10.10", True, 7638)
finally:
    for proc in processes:
        proc.terminate()
        proc.wait()
    for ns in reversed(names):
        subprocess.run(["ip", "netns", "del", PREFIX + ns], capture_output=True)
