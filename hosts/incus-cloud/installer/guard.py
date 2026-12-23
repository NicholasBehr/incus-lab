"""Validate the offline Debian bootstrap disk. Never probe by mounting it."""

import ipaddress
import json
import pathlib
import re
import subprocess
import sys


def validate(devices, root_uuid):
    disks = [d for d in devices if d["type"] not in ("loop", "rom", "zram")]
    if len(disks) != 1:
        raise ValueError("expected exactly one disk, detach additional storage")
    disk = disks[0]
    if (disk["name"], disk["type"], disk["pttype"]) != ("sda", "disk", "gpt"):
        raise ValueError("expected GPT on /dev/sda")
    if disk["size"] < 160_000_000_000 or disk["ro"] or disk["fstype"]:
        raise ValueError("expected a writable 160 GB or larger system disk")
    if not re.fullmatch("[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", root_uuid):
        raise ValueError("missing Debian root UUID")
    root = False
    seen = set()
    for part in disk.get("children", []):
        if part["type"] != "part" or part.get("children") or any(part["mountpoints"]):
            raise ValueError("partition in use")
        kind = part["parttype"]
        if kind in seen:
            raise ValueError("duplicate partition type")
        seen.add(kind)
        if kind == "0fc63daf-8483-4772-8e79-3d69d8477de4":
            root = part["fstype"] == "ext4" and part["uuid"] == root_uuid
        elif kind == "c12a7328-f81f-11d2-ba4b-00a0c93ec93b":
            if part["fstype"] != "vfat" or part["size"] > 2**30:
                raise ValueError("unexpected EFI partition")
        elif kind == "21686148-6449-6e6f-744e-656564454649":
            if part["fstype"] or part["size"] > 8 * 2**20:
                raise ValueError("unexpected BIOS partition")
        else:
            raise ValueError("unknown partition, refusing to erase")
    if not root:
        raise ValueError("expected original Debian ext4 root")
    return disk["size"]


def network(address):
    if address == "none":
        return "# IPv4 only"
    interface = ipaddress.IPv6Interface(address)
    if interface.network.prefixlen != 64 or not interface.ip.is_global:
        raise ValueError("expected a global IPv6 address with /64")
    return (
        f"[Network]\nAddress={interface}\n[Route]\nGateway=fe80::1\nGatewayOnLink=yes"
    )


if __name__ == "__main__":
    if sys.argv[1] == "network":
        print(network(sys.argv[2]))
    else:
        args = pathlib.Path("/proc/cmdline").read_text().split()
        (uuid,) = [v.split("=", 1)[1] for v in args if v.startswith("bootstrap.root=")]
        fields = "NAME,TYPE,PTTYPE,FSTYPE,PARTTYPE,UUID,SIZE,MOUNTPOINTS,RO"
        data = subprocess.check_output(["lsblk", "-Jbo", fields])
        print(validate(json.loads(data)["blockdevices"], uuid))
