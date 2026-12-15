# Home Assistant and ZHA

`home-assistant` is a native NixOS Incus container with Home Assistant **2026.12.2**
from pinned Nixpkgs, ZHA, and the official Companion app's `mobile_app` integration.
There is no Docker, Supervisor, HACS, MQTT broker or Zigbee2MQTT. Dependencies ship
in the immutable image; runtime pip is disabled. This native installation is
maintained by Nixpkgs rather than supported upstream by Home Assistant.

## Configuration and state

Edit `guests/home-assistant/default.nix` to add integrations, automations, scripts
and scenes, then rebuild and rotate the root. `configuration.yaml` links to the
immutable configuration. Frontend, history and logbook are enabled; automation,
script and scene configuration is initially empty. `default_config` is omitted
to avoid Bluetooth, multicast discovery and unrequested cloud integrations.
Home Assistant uses its default HTTP settings. The guest firewall limits port
8123 to loopback. Tailscale Serve terminates TLS on tailnet port 443 and forwards
the byte stream to `127.0.0.1:8123`. Home Assistant sees the loopback peer for
all clients. Leave **Trust X-Forwarded-For** off. Fresh installations require
no HTTP settings confirmation.
The package patch `declarative-onboarding.patch` suppresses upstream onboarding's
automatic weather, Google TTS, radio browser and shopping-list integrations.
Owner creation, ZHA setup, device pairing and mobile registration use the standard
UI flows and remain persistent runtime enrollment rather than YAML configuration.

Initial resources are two CPUs, 2 GiB RAM, a 16 GiB replaceable root and one
independent 16 GiB filesystem custom volume `fast/NAME-persist` at `/persist`.
`/persist/home-assistant` holds SQLite history (30 days), ZHA's database and local
coordinator backups, accounts, tokens and mobile registrations. Tailscale identity
lives in `/persist/tailscale`. Preserve the NixOS fixed numeric `hass` UID/GID.
The actual mount and identity marker are checked before state preparation,
Home Assistant and Tailscale start. Missing, wrong or uninitialized volumes block
startup. No secondary volume, external mount or VirtioFS opt-in is required.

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
access is granted. The guest further restricts that socket to `hass`. Internet
egress and existing Tailscale transport exceptions remain available. Agents must
not apply these changes to live production networking.

Reserve `192.168.1.2` through DHCP or set it statically on the SLZB. Keep Radio 2
(CC2674P10) in **Zigbee coordinator** mode and confirm its TCP port in the serial
settings (`7638` is the vendor default). Use ZHA radio type **znp** and serial path
**socket://192.168.1.2:7638**. Only this ZHA instance may own that radio connection.
Radio 1 stays reserved for future Thread: no OTBR, Matter or Thread networking is
enabled in this image. Server rotation does not change coordinator firmware.

Changing the shared radio endpoint updates the guest firewall and host exception
when their respective artifacts are applied. Reconfigure ZHA's stored serial path
separately; root rotation does not rewrite Zigbee enrollment. Thread/IPv6 expansion
requires a separate network design.

## Deployment and mobile app

Follow [deployment](deployment.md), choosing **Build guest → home-assistant**.
Outputs are `home-assistant-container-image` and `home-assistant-container-metadata`.
On the operator's host, create the non-ephemeral service from the imported alias:

```sh
sudo deploy-guest create prod home-assistant HOME_ASSISTANT_IMAGE_ALIAS
```

The CLI acquires the lifecycle lock, provisions and initializes the volume, and
checks local HTTP health. Initial health deliberately does not require a physical
radio, user account or Tailscale enrollment. In the Incus UI, select project
`prod`, open `home-assistant`, and open its **Terminal** as root:

```sh
enroll-service list
enroll-service enroll tailscale
enroll-service status
systemctl restart service-tailscale-activate service-tailscale-serve
tailscale serve status
```

Enable tailnet HTTPS/MagicDNS and the existing user-to-`tag:app` TCP 443 grant;
see [Tailscale policy](tailscale.md). Open the full HTTPS Serve address and create
the owner account. Add **Zigbee Home Automation** in **Settings → Devices &
services**, select manual setup, `znp`, and `socket://192.168.1.2:7638`. Form a new
network for this fresh installation, then pair devices. Check reconnect after
restarting Home Assistant. There is no trusted-network login, Funnel, guest SSH,
LAN or direct tailnet access to port 8123.

Install official Home Assistant Companion and Tailscale on the phone. With
Tailscale connected and authorized for the service, manually enter the **same
full HTTPS Serve URL** in Companion and sign in. Use it at home and away;
LAN autodiscovery is disabled. Grant the required OS background/VPN permissions.
Mobile registration, webhooks and WebSockets use that single HTTPS endpoint;
there is no extra port or public webhook. Callbacks need a working tailnet
connection. Standard push notifications can additionally depend on external
platform push services and Internet access; this does not provide offline push.

## Upgrade and recovery

All local state and ZHA backups share one quiesced volume recovery point. The
physical radio keeps live network state outside Incus and is not snapshotted by
service backup. ZHA's coordinator backups support recovery, but restores must
account for radio state and counters. Never reset or flash the real coordinator
to rehearse a service restore.

Use `deploy-guest rotate`: it requires a fresh verified off-host backup of the
volume and exact old immutable image, retaining the recovery pair under the
lifecycle lock. Home Assistant can migrate recorder, `.storage` and ZHA formats
on startup. Treat upgrades as incompatible with the old root unless release
notes and rehearsal establish compatibility. Do not downgrade only the root
against migrated state. [Recovery](restore.md) pairs the old image and matching
volume backup and loses writes after the selected point. Rollback never discards
those writes automatically.

## Verification

Run `home-assistant-guest`, `home-assistant`, `network-policy` and relevant lint
checks individually. Assertions cover persistence guards, loopback ingress,
mobile/ZHA inclusion, absence of MQTT and test-project exclusion from the radio
bridge. The network test exercises both bridges with synthetic addresses, exact
exception scope, IPv6 denial, reloads and multicast isolation with bridge
netfilter enabled and disabled.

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
database integrity and root replacement retaining volume data while removing
root-only files. Physical pairing/reconnect and actual Companion enrollment need
operator acceptance after deployment. Record exactly what ran; HTTP health alone
does not prove those acceptance cases. Shared storage/lifecycle changes also need
the synthetic Incus/ZFS/Borg container and VirtioFS VM restore suite.
