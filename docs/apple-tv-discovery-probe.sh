#!/usr/bin/env bash
# Run as root in the Home Assistant guest with the Apple TV awake.
set -euo pipefail

if [[ $# != 1 || ! $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "Usage: bash apple-tv-discovery-probe.sh APPLE_TV_TAILSCALE_IPV4" >&2
    exit 2
fi

target=$1
source_ip=$(ip -j -4 route get "$target" |
    jq -er '.[0] | select(.dev == "tailscale0") | .prefsrc // .src') || {
    echo "No IPv4 route to $target through tailscale0." >&2
    exit 2
}
hass_pid=$(systemctl show home-assistant.service --property=MainPID --value)
if [[ $hass_pid == 0 ]]; then
    echo "The Home Assistant service must be running." >&2
    exit 2
fi
hass_python=$(readlink "/proc/$hass_pid/exe")
hass_python_path=$(tr '\0' '\n' <"/proc/$hass_pid/environ" | sed -n 's/^PYTHONPATH=//p')
PYTHONPATH=$hass_python_path "$hass_python" -B - "$source_ip" "$target" <<'PY'
import asyncio
from ipaddress import IPv4Address
import sys

import pyatv
from pyatv.core.scan import ZeroconfUnicastScanner
from zeroconf import IPVersion
from zeroconf.asyncio import AsyncZeroconf

source, target = map(IPv4Address, sys.argv[1:])
original_lookup = ZeroconfUnicastScanner._lookup_services_and_models


async def lookup(self, timeout):
    # Apply the image's discovery correction in this process only.
    for services in self.infos_by_address_type.values():
        for service_type in self._services:
            services.setdefault(f"{service_type}.", None)
    return await original_lookup(self, timeout)


async def main():
    ZeroconfUnicastScanner._lookup_services_and_models = lookup
    zeroconf = AsyncZeroconf(
        interfaces=[str(source)], unicast=True, ip_version=IPVersion.V4Only
    )
    try:
        await zeroconf.zeroconf.async_wait_for_start()
        devices = await pyatv.scan(
            asyncio.get_running_loop(), hosts=[str(target)], timeout=3, aiozc=zeroconf
        )
    finally:
        await zeroconf.async_close()
    if not devices:
        print(f"No matching discovery reply for {target} via {source}.")
        return 1
    for device in devices:
        services = ", ".join(f"{service.protocol.name}:{service.port}" for service in device.services)
        print(f"Discovered {device.name} at {device.address} ({services})")
    return 0


raise SystemExit(asyncio.run(main()))
PY
