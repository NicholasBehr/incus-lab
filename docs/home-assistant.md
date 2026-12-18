# Home Assistant and Zigbee2MQTT

`home-assistant` is a native NixOS Incus container with Home Assistant **2026.12.2**
from pinned Nixpkgs, Zigbee2MQTT, Mosquitto and the official Companion app's
`mobile_app` integration. All three services share one guest and one Tailscale
identity. Both web interfaces share one HTTPS listener. Dependencies ship
in the immutable image; runtime pip is disabled. This native installation is
maintained by Nixpkgs rather than supported upstream by Home Assistant.

## Configuration and state

Edit `guests/home-assistant/default.nix` to add integrations, scripts and
scenes, then rebuild and rotate the root. `configuration.yaml` links to the
immutable configuration. Create automations in Home Assistant. Its editor
writes `/persist/home-assistant/automations.yaml`, initialized only if missing.
Frontend, history and logbook are enabled. `default_config` is omitted
to avoid enabling unrelated integrations. Apple TV loads Zeroconf for discovery,
but the isolated bridge does not forward LAN multicast.
Home Assistant uses its default HTTP settings. The guest firewall limits port
8123 to loopback. Tailscale Serve terminates TLS on tailnet port 443 and forwards
the byte stream to Nginx on `127.0.0.1:8081`. Nginx routes `/zigbee2mqtt/`
to loopback port 8080 and all other paths to Home Assistant on loopback port
8123. Both routes support WebSockets. Home Assistant sees the loopback peer for
all clients. Leave **Trust X-Forwarded-For** off. Fresh installations require
no HTTP settings confirmation.
The package patch `declarative-onboarding.patch` suppresses upstream onboarding's
automatic weather, Google TTS, radio browser and shopping-list integrations.
After owner onboarding finishes, Home Assistant runs its MQTT configuration
flow against Mosquitto on `127.0.0.1:1883` using MQTT 5 and default discovery.
It retries failed validation after 5 and 30 seconds. On subsequent startups,
including upgrades, it fills in a missing registration. Existing entries,
including disabled entries, and active setup flows are left alone. Disable
the integration to keep it off. Deleting it allows enrollment on next startup.

Initial resources are two CPUs, 2 GiB RAM, a 16 GiB replaceable root and one
independent 16 GiB filesystem custom volume `fast/NAME-persist` at `/persist`.
`/persist/home-assistant` holds SQLite history (30 days), accounts, tokens, MQTT
enrollment and mobile registrations. Mosquitto stores retained messages in
`/persist/mosquitto`. Zigbee2MQTT stores its writable configuration, generated
network credentials, device database and coordinator backup in
`/persist/zigbee2mqtt`. The image seeds configuration once and overrides the
serial endpoint on each start. Tailscale identity lives in `/persist/tailscale`.
Preserve the fixed numeric IDs of `hass`, `mosquitto` and `zigbee2mqtt`. The
actual mount and identity marker are checked before state preparation, Home
Assistant, Mosquitto, Zigbee2MQTT and Tailscale start. Missing, incorrect or
uninitialized volumes block startup. No secondary volume, external mount or
VirtioFS opt-in is required.

## Radio and network

Shared settings are in `guests/home-assistant/network.nix`. Production's exclusive
managed bridge is `incusha0`, using `10.78.0.1/24` and `fd78:1ab0::1/64`. The
operator must apply the reviewed host configuration before provisioning. It adds
the bridge and `home-assistant` profiles: production's uses `incusha0`, while
test's uses ordinary `incusbr0`. The test project's restricted allowlist remains
**only** `incusbr0`, preventing access to the radio bridge. Existing service
profiles retain their network. Reserve `incusha0` for this one service; another
production guest attached there would inherit its host-level radio exception.

Both bridges use the same NAT, public DNS, anti-spoof and application isolation
policy. The sole additional application route is from `incusha0` to the configured
radio's exact IPv4 address and TCP port, initially **192.168.1.2:7638**. No radio
HTTP management, other LAN ports/addresses, UDP, multicast discovery or IPv6 radio
access is granted. The guest further restricts that socket to `zigbee2mqtt`. Internet
egress and existing Tailscale transport exceptions remain available. Agents must
not apply these changes to live production networking.

Reserve `192.168.1.2` through DHCP or set it statically on the SLZB. Keep Radio 2
(CC2674P10) in **Zigbee coordinator** mode and confirm its TCP port in the serial
settings (`7638` is the vendor default). The image uses the
`zstack` adapter at `tcp://192.168.1.2:7638`. Give Zigbee2MQTT exclusive access.
The test project skips Zigbee2MQTT entirely. Radio 1 remains reserved for Thread.
Changing the shared endpoint requires rebuilding the guest and applying the
corresponding host firewall change.

## Fresh Zigbee setup

This image starts a fresh network on first production startup with a ready
coordinator. It does not import ZHA state. Before starting it, disable the old
ZHA integration if present, release the coordinator and prepare it for a fresh
network. Re-pair devices and review any automations that used old entity IDs.
No existing Home Assistant storage is rewritten by a migration script.

Mosquitto accepts anonymous clients on `127.0.0.1:1883` only, with read/write
access to `homeassistant/#` and `zigbee2mqtt/#`. Keep this a dedicated guest.

## Zigbee2MQTT web interface

Zigbee2MQTT uses one shared administrator token. It has no named user
accounts or Home Assistant single sign-on. The bridge connects to MQTT and
the coordinator automatically. Its web listener stays off until enrollment.

In the guest's root terminal, run the following command and enter a random
token from your password manager twice (at least 32 letters, digits, hyphens or
underscores). The prompt hides input. This also rotates an existing token.

```sh
enroll-zigbee2mqtt-admin
```

The command saves the token in `/persist/zigbee2mqtt/frontend-secret.yaml`
and restarts Zigbee2MQTT. Existing tokens survive upgrades. In Home Assistant,
select **Zigbee2MQTT → Open Zigbee2MQTT** and enter the token in the frontend.
The shortcut is admin-only. Anyone with tailnet access to the guest can reach
`/zigbee2mqtt/` directly, so keep the token private. Both apps share a browser
origin. If the frontend returns 502 after enrollment, check the coordinator
and `systemctl status zigbee2mqtt`. Home Assistant runs independently.

## Deployment and mobile app

Follow [deployment](deployment.md), choosing **Build guest → home-assistant**.
Outputs are `home-assistant-container-image` and `home-assistant-container-metadata`.
On the operator's host, create the non-ephemeral service from the imported alias:

```sh
sudo deploy-guest create prod home-assistant HOME_ASSISTANT_IMAGE_ALIAS
```

The CLI acquires the lifecycle lock, provisions and initializes the volume, and
checks Mosquitto and local HTTP health. Initial health deliberately does not
require a physical radio, user account or Tailscale enrollment. In the Incus UI,
select project `prod`, open `home-assistant`, and open its **Terminal** as root:

```sh
enroll-service list
enroll-service enroll tailscale
enroll-service status
systemctl restart service-tailscale-activate service-tailscale-serve
tailscale serve status
```

Enable tailnet HTTPS/MagicDNS and the existing user-to-`tag:app` TCP 443 grant;
see [Tailscale policy](tailscale.md). Open the full HTTPS Serve address and create
the owner account. Finish onboarding and follow the [Zigbee2MQTT admin
enrollment](#zigbee2mqtt-web-interface) above. MQTT setup is automatic.
Check that the Zigbee2MQTT bridge appears and is online. Use **Permit join**
in the Zigbee2MQTT web interface to pair devices. Alternatively, in **Developer tools →
Actions**, run [MQTT publish](https://www.zigbee2mqtt.io/guide/usage/mqtt_topics_and_messages.html#zigbee2mqtt-bridge-request-permit-join)
with this YAML to open pairing for 60 seconds, then put a device in pairing mode.

```yaml
action: mqtt.publish
data:
  topic: zigbee2mqtt/bridge/request/permit_join
  payload: '{"time":60}'
  retain: false
```

Send `{"time":0}` to close pairing early. Verify the device appears in Home
Assistant and reports state after a restart. There is no trusted-network login,
Funnel, guest SSH, LAN or direct tailnet access to port 8123.

Install official Home Assistant Companion and Tailscale on the phone. With
Tailscale connected and authorized for the service, manually enter the **same
full HTTPS Serve URL** in Companion and sign in. Use it at home and away;
LAN autodiscovery is disabled. Grant the required OS background/VPN permissions.
Mobile registration, webhooks and WebSockets use that single HTTPS endpoint;
there is no extra port or public webhook. Callbacks need a working tailnet
connection. Standard push notifications can additionally depend on external
platform push services and Internet access; this does not provide offline push.

## Apple TV and the living room light

After rotating to an image with `apple_tv`, use **Settings → Devices & services
→ Add integration → Apple TV**. Enter the Apple TV's Tailscale IPv4 address and
select **Connect directly over Tailscale**. Wake the Apple TV and make sure
AirPlay is enabled. Continue when Home Assistant shows the device
confirmation, then enter the PIN displayed by the Apple TV.

Direct setup reads AirPlay 2 details over TCP 7000. Both setup and reconnect
require a route through the guest's `tailscale0` interface. Pairing and
playback also use additional TCP ports advertised by the Apple TV inside the
AirPlay session. Scope any tailnet grant to the Home Assistant guest and
Apple TV device. Direct setup needs no UDP 5353 grant, LAN opening or subnet
router. Leave Home Assistant's network adapters on **Autoconfigure**.

An existing entry added through discovery must be removed and added again to
use direct setup. Existing entries keep their discovery-based behavior. The
image also patches directed mDNS discovery for devices that do reply with the
requested address. See the [discovery lab results](apple-tv-discovery-lab.md).

To troubleshoot mDNS separately, copy
[the standalone probe](apple-tv-discovery-probe.sh) into the guest and run it
from the Incus terminal with the Apple TV's Tailscale IPv4 address.

```sh
bash apple-tv-discovery-probe.sh APPLE_TV_TAILSCALE_IPV4
```

The probe uses the running Home Assistant installation's pyatv and applies the
correction in its own process. It sends one directed scan over `tailscale0`
from an ephemeral UDP source port. It does not restart the service, pair the
device, or modify configuration.

If selecting Apple TV immediately gives `Invalid handler specified`, check
the deployed image revision and Home Assistant logs before troubleshooting
connectivity. The picker can list Apple TV even when its setup code fails
to import. Look for `apple_tv.config_flow`, `pyatv` or `ModuleNotFoundError`
under **Settings → System → Logs**. Runtime pip is disabled, so missing
dependencies require an updated image.

Check the player entity in **Developer tools → States** during playback.
Paste [the automation](livingroom-apple-tv.yaml)
into a new automation's YAML editor, replacing every occurrence of
`media_player.apple_tv` with the actual player entity ID and adjusting
`light.hue_livingroom` if your MQTT light has a different entity ID. If you
already imported the previous automation, replace its YAML. When playback
starts, the automation turns off a light that was on and remembers that
until the player reports pause, idle, or off for three
seconds. It then restores the light if it is still off. A brief seek or
pause preserves the original light state. A light that was already off
stays off. Turning the light on manually during playback cancels the
pending restore. The automation uses playback state alone, so YouTube
works when the media type is missing. Music playback also triggers it.
A player disconnect leaves the light alone. Home Assistant restarts
and automation reloads clear the pending restore.

## Upgrade and recovery

All local state and Zigbee2MQTT backups share one quiesced volume recovery point. The
physical radio keeps live network state outside Incus and is not snapshotted by
service backup. Zigbee2MQTT coordinator backups support recovery, but restores must
account for radio state and counters. Never reset or flash the real coordinator
to rehearse a service restore.

Use `deploy-guest rotate`: it requires a fresh verified off-host backup of the
volume and exact old immutable image, retaining the recovery pair under the
lifecycle lock. Home Assistant can migrate recorder and `.storage` on startup.
Zigbee2MQTT can also update its configuration and database. Treat upgrades as
incompatible with the old root unless release notes and rehearsal establish
compatibility. Do not downgrade only the root against migrated state.
[Recovery](restore.md) pairs the old image and matching volume backup and loses
writes after the selected point. Rollback never discards those writes
automatically.

## Verification

Run `home-assistant-guest`, `home-assistant`, `network-policy` and relevant lint
checks individually. Assertions cover persistence guards, loopback ingress,
mobile/MQTT inclusion, exclusive radio ownership and test-project exclusion from
the radio bridge. The network test exercises both bridges with synthetic
addresses, exact exception scope, IPv6 denial, reloads and multicast isolation
with bridge netfilter enabled and disabled.

Use the low-memory evaluate-then-build procedure:

```sh
nix path-info --derivation \
  "path:$PWD#home-assistant-container-image" \
  "path:$PWD#home-assistant-container-metadata" > /tmp/home-assistant-derivations
xargs -r nix-store --realise --option max-jobs 1 --option cores 1 \
  < /tmp/home-assistant-derivations
```

Rehearse the actual image through restricted `lab-test` using the `incus-test`
skill, independent synthetic storage and no production radio or identity. Check
mount refusal, owner authentication/API/WebSockets, mobile integration loading,
synthetic MQTT discovery and retained messages, database integrity and root
replacement retaining volume data while removing root-only files. Run
`tests/home-assistant-frontend-smoke.sh` inside the marked disposable guest
to check the packaged frontend with a synthetic bridge, including asset loading
and WebSocket authentication through Nginx. Physical
pairing/reconnect and actual Companion enrollment need operator acceptance after
deployment. Record exactly what ran; HTTP health alone does not prove those
acceptance cases. Shared storage/lifecycle changes also need the synthetic
Incus/ZFS/Borg container and VirtioFS VM restore suite.
