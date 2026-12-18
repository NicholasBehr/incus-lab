# Apple TV discovery over Tailscale

The experiments used the repository's Home Assistant 2026.12.2 image with
pyatv 0.18.0 in the Incus `test` project. A private Headscale control plane
connected two synthetic Tailscale nodes inside the disposable container. No
LAN or public port was opened.

## Findings

The unmodified Home Assistant setup flow failed to discover the simulator even
though a direct UDP probe received its AirPlay records over the same Tailscale
tunnel. The pinned pyatv Zeroconf scanner initialized its per-host service list
before AirPlay and the other protocol handlers were added. Its fallback
therefore omitted the AirPlay PTR request. This matches
[Home Assistant issue #184270](https://github.com/home-assistant/core/issues/184270).

A temporary correction filled the per-host list with the registered service
types. The repository now applies that correction at build time in
[`pyatv-unicast-services.patch`](../guests/home-assistant/pyatv-unicast-services.patch).
The original lab results were as follows. The patched image also reproduced
the three tests directed at the simulator's Tailscale IP.

| Endpoint and response | Setup result |
| --- | --- |
| Tailscale IP, no reply | No devices found |
| Tailscale IP, reply advertised a different LAN IP | No devices found |
| Tailscale IP, reply advertised the queried Tailscale IP | Reached device confirmation |
| Separate simulated LAN endpoint, matching IP reached via a single-device Tailscale subnet route | Reached device confirmation |

For the routed test, Home Assistant routed `192.0.2.43/32` through
`tailscale0`. The synthetic router's source NAT made the discovery query
arrive from the simulator's own subnet. This test verified discovery across
the tunnel and the final local hop.

## Playback and light restoration

The patched image discovered and paired with pyatv's simulated Media Remote
Protocol (MRP) device using the real Home Assistant setup form and a synthetic
PIN. It received playback changes over Tailscale. A simulated Zigbee2MQTT
light used MQTT discovery and published state feedback to the container's
Mosquitto broker. The [automation](livingroom-apple-tv.yaml) published commands
to the same broker a physical light would use. This rehearsal used the
earlier automation that filtered by media type.

| Event | Observed MQTT result |
| --- | --- |
| Music alone | No command |
| Video starts with the light on | `OFF` |
| Brief pause then resume | No restore and no duplicate `OFF` |
| Stop, sustained pause, idle, or switch from video to music | `ON` after the delay |
| Video starts and stops with the light already off | No command |
| Manual light-on followed by manual light-off during video | No restore |
| Device disconnects during video | No restore |

The standalone discovery probe discovered the simulated MRP service without
pairing. The pyatv package build ran 1,239 upstream tests successfully and
skipped five. Nix formatting and the `home-assistant-guest` check passed.
The simulated device provides MRP directly. The test does not cover newer
tvOS versions that tunnel MRP over AirPlay or the behavior of individual apps.

## Explicit service details

A second rehearsal supplied the DNS-SD service type, port, and TXT properties
directly to pyatv for one Tailscale address. The simulator had no mDNS
listener, and the guest blocked UDP 5353 to that peer. Home Assistant's setup
flow reached confirmation, accepted the synthetic MRP PIN, and created a
working media player. The player reconnected after a Home Assistant restart.
The MQTT light checks above passed again. Separately, a simulated AirPlay 2
server accepted HAP PIN pairing and verified the pairing on a fresh TCP
connection using explicit AirPlay details.

The physical Apple TV answered an AirPlay RTSP `GET /info` request from a
disposable peer on the same tailnet. The reply contained the Apple TV model,
the AirPlay capabilities, the device identifier, and AirPlay TXT data.
This supplies the AirPlay service metadata without a LAN lookup. Directed
mDNS queries for AirPlay, Companion, RAOP, and device info received no reply
from the physical Apple TV's Tailscale address.

Using those details, the disposable peer completed AirPlay 2 HAP PIN pairing
with the physical Apple TV. pyatv then opened the MRP control tunnel over
AirPlay and returned a playback update. The Home Assistant simulation used
explicit MRP records. The direct physical test exercised the AirPlay-tunneled
protocol from a standalone pyatv client.

The packaged **Connect directly over Tailscale** option was then exercised
against an AirPlay 2 simulator that carried MRP through the encrypted event
and data channels. Home Assistant used Autoconfigure and the peer could
receive no mDNS traffic. Default setup failed to discover it. Direct setup
read the RTSP details, paired, and reconnected after a Home Assistant restart.
It rejected a non-Tailscale address before trying to contact it. The broker
checks covered playback with an unknown media type, stop and pause, an
already-off light, manual overrides, and a device disconnect. The packaged
metadata reader separately accepted the physical Apple TV. Full packaged
pairing on the physical device remains an operator verification step.

In the longer physical test, YouTube reported app ID
`com.google.ios.youtube` and emitted `Idle → Playing → Paused` push updates
over the direct Tailscale connection. Its media type remained `Unknown`.
The earlier automation's video-type condition skipped that playback.
The current automation uses playback state alone, which also applies to
music and any other media that reports `playing`.

## What this means for the physical Apple TV

A TCP response on port 7000 establishes AirPlay TCP reachability. A separate
UDP probe to the physical Apple TV's Tailscale IP timed out. The scanner
correction can make Home Assistant send the missing service queries, but it
cannot make tvOS answer them over its VPN interface or advertise the
Tailscale IP.

If the physical Apple TV answers directed mDNS from its LAN, a separate
Tailscale subnet router advertising only the Apple TV's reserved LAN IP is
the lab-tested design for keeping Home Assistant's traffic inside Tailscale
as far as the router. The router makes the final LAN hop. The Home Assistant
scanner correction and an access grant for that single destination are still
needed with the tested versions. The explicit AirPlay approach also supports
pairing through the Apple TV's own Tailscale address.
