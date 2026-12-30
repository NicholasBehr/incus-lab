# Standalone gateway

The gateway is an x86_64 NixOS Tailscale exit node. For the Dutch exit,
confirm physical placement in the Netherlands, private VPN permission,
traffic limits, public IP and rescue access before ordering.

Use the **same `gateway-install` command** for both operations.

| Operation | What happens |
| --- | --- |
| Upgrade | Stages a NixOS generation. Keeps the hostname, WAN settings, console password and Tailscale keys. Reboot manually. |
| Fresh install | **Erases every partition on the selected disk**, installs NixOS and reboots. Choose a hostname and password and enroll a new node. |

There is no scheduled upgrade, Kafka consumer or backup requirement.
Keep a working provider console and rescue path. The installed gateway has
no SSH server. An upgrade can interrupt forwarding at reboot.

## Get a release

The [workflow](../.github/workflows/build-gateway.yml) builds the installer
and recovery ISO when selected by the CI planner. Changes to either
derivation, including indirect dependencies, require an increase to the
gateway version. A change to [VERSION](../hosts/gateway/VERSION)
on main publishes the artifacts, checksums and attestations under
`gateway-vMAJOR.MINOR.PATCH`. Use the digest-pinned command in the release
notes as root. For private releases, fetch on an authenticated workstation
and transfer the archive through a trusted channel. Keep tokens out of the
command. A checksum downloaded alongside an archive alone cannot authenticate
its origin. Verify the GitHub attestation or compare the digest against a
trusted build before extraction.

For a local build, use a private, empty directory under /root.

```sh
sha256sum -c gateway-install.tar.sha256 &&
  tar -xf gateway-install.tar &&
  ./gateway-install --check &&
  ./gateway-install
```

After activation and verification, remove the downloaded archive and
extracted bundle to recover about 1.2 GB per release. Retain the previous
boot generation until recovery is no longer needed.

## Upgrade an existing gateway

The installer detects /etc/gateway-version, /run/current-system and
/var/lib/gateway/console.hash. Check the current and target versions before
typing `UPGRADE hostname`. If you see a fresh-install prompt and need to
retain identity, **cancel** and investigate missing state.

The upgrade leaves `/etc/systemd/network/10-gateway.network` untouched.
A missing file stops the upgrade, including on 0.1.0 installations. Before
upgrading such a system, prepare a MAC-matched file as described under
recovery, including link group 42. Never use a fresh install to repair a
missing file if you need to keep the current identity.

The installer mounts the compressed store locally, imports the selected
system into Nix and prepares the next GRUB boot. It does not partition the
disk or activate the new system in the running session. A failed upgrade
never triggers an erase. Repeating a staged or current release is a no-op.
If a different generation is pending, inspect it first.

Run `systemctl reboot` when ready. Verify `cat /etc/gateway-version`,
`cat /etc/hostname`, `systemctl --failed`, `tailscale status` and forwarding from an
authorized client. If boot fails, use the console to select the previous
GRUB generation. Booting it does not reset the system profile. Inspect
`nix-env -p /nix/var/nix/profiles/system --list-generations`, select the
known good generation with `--switch-generation NUMBER`, then run
`/nix/var/nix/profiles/system/bin/switch-to-configuration boot` to make
that selection persistent. This rolls back system software only.

## Fresh install or recovery

Unrecognized systems, including Debian and incomplete gateway installations,
offer fresh installation. Use `./gateway-install --fresh` to explicitly
request that same operation on a recognized but broken gateway.
**This destroys the old Tailscale identity and all disk contents.**
If the existing OS cannot run the preflight, reinstall Debian 13 first.

The tested minimum is a KVM VM with 1 vCPU, 1 GiB RAM, UEFI with Secure
Boot off, a single 10 GB SCSI (/dev/sda) or VirtIO block (/dev/vda)
disk and one Ethernet uplink. Allow 2 GB free for download, extraction and
staging. Use a Linux root shell with systemd, kexec support, coreutils,
iproute2, util-linux, curl and tar. The source must be a GPT ext4 partition
on sda or vda. LVM, encrypted roots and NVMe are unsupported.

The installer selects a unique disk and WAN automatically. With both sda
and vda present, the second disk must have a stable by-id name and no
detected partitions, filesystems or mounts. Verify the disk yourself.
Selecting a second disk leaves Debian and the root-only staging copy
on the source. Select the new boot disk in firmware, then remove the
staging copy from Debian after verifying the install. With multiple
Ethernet default routes, enter the desired interface name. `--check`
stops if either choice requires input.

Review the generated networkd file before confirming. The installer binds
the WAN by MAC, records the MTU and assigns link group 42 for forwarding.
Only the selected interface is configured. Replacing the NIC may require
updating the MAC through the console.

- IPv4 requires a DHCP route and dynamic address or a static route and
  one fixed address. DHCP renews its lease and DNS settings at boot.
- IPv6 supports router advertisements (including RA-directed DHCPv6)
  or one static address and gateway. An absent IPv6 configuration leaves
  RA enabled. Both default routes must use the chosen WAN.
- Static settings require usable upstream DNS from `resolvectl dns DEVICE`
  or a plain resolv.conf when resolvectl is absent. Loopback stubs, mixed
  address modes within one family, off-subnet gateways without a link-local
  IPv6 next hop, VLANs, bonds and policy routing are outside the supported
  layout. Do not bypass a preflight failure by relabelling routes.

1. Review the disk and WAN and type `INSTALL` to proceed. Press Enter to
   keep a valid existing hostname or type a unique lowercase DNS label such
   as `gateway-nl-01`. Enter a strong console password twice.
2. Check the disk again. The final confirmation includes its path and
   hostname, for example `ERASE /dev/vda gateway-nl-01`. SSH disconnects
   at kexec. The temporary `gateway-installer` console needs no login.
   Follow progress on the serial console and wait for the chosen hostname
   before signing in as root with the new console password.
3. Verify console login, addresses and routes, DNS, `systemctl --failed`
   and `nft list table inet gateway`. Retire any old device registration
   and run `tailscale up --advertise-exit-node --accept-dns=false`.
   Approve the routes and restrict internet access to intended clients.
   Verify both observed public IP addresses and their geolocation.

No external controller, cloud-init settings, Nix installation or ISO
upload is required. The small initrd locates the source by PARTUUID,
copies the compressed store to RAM and detaches the original disk.
The installer verifies the manifest, disk and payload before running
disko. If the original OS boots again, inspect the console and the
root-only staging directory /.gateway-install before retrying. Its
manifest contains a password hash. Never share it. An interruption
after partitioning may require provider recovery.

Tailscale handles authorization and masquerading. The gateway firewall
blocks common private IPv4 destinations and restricts IPv6 forwarding to
2000::/3. The client still needs its own kill switch. No peer forwarding,
torrent client or backup relay is configured.

## Forwarding performance

For the Amsterdam Aluy deployment we use 2 vCPUs, 1 GiB RAM and a 10 GB
disk. The Debian interface name changed from `eth0` to `ens18` on NixOS.
Starting with 0.2.1, udev uses the saved `MACAddress=` line to apply
[Tailscale's UDP forwarding settings](https://tailscale.com/docs/reference/best-practices/performance)
when the WAN appears, including after an upgrade. Unsupported offloads
can reduce throughput but do not block network setup.

Find the WAN with `ip link show group 42`. Substitute its name below.

```sh
ethtool -k ens18 | grep -E 'rx-udp-gro-forwarding|rx-gro-list'
```

Expect `rx-udp-gro-forwarding: on` and `rx-gro-list: off` on supported
devices. The included `iperf3` command starts no background listener.
To measure forwarded UDP, run a reverse UDP test from an authorized
client using this exit node against a public test server that permits UDP.
Use the same endpoint and rate when comparing loss and throughput. A TCP
test on the gateway exercises a different path.

## Local builds and recovery ISO

Build on x86_64 Linux. Use `gateway-iso` with a different result link for
the optional recovery ISO.

```sh
drv=$(nix path-info --derivation path:.#gateway-install) &&
  nix-store --realise --option max-jobs 1 --option cores 1 --add-root "$PWD/result-gateway" "$drv"
(cd result-gateway && sha256sum -c gateway-install.tar.sha256)
```

The ISO grants root console access. Booting it leaves disks untouched.
For a **destructive** manual recovery, inspect
`lsblk -o NAME,SIZE,MODEL,SERIAL,MOUNTPOINTS` first. Replace both occurrences
of `sda` with `vda` for VirtIO block and choose a unique hostname.
Run each step only after the previous one succeeds. Detach after shutdown.
The ISO cannot discover the previous OS network settings. Before erasing,
prepare `/root/10-gateway.network` in the live environment from a saved
configuration or this DHCP example. Replace the MAC with the WAN MAC
from `ip link`. For static service use `DHCP=no`, `IPv6AcceptRA=no` and
one `Address=` (with prefix) and `Gateway=` per family plus `DNS=` entries.

```ini
[Match]
MACAddress=02:00:00:00:00:01
[Link]
Group=42
[Network]
DHCP=ipv4
IPv6AcceptRA=yes
[DHCPv4]
UseHostname=no
[DHCPv6]
UseHostname=no
```

```sh
/etc/gateway-disko-sda
install -d -m 0700 /mnt/var/lib/gateway
install -Dm644 /root/10-gateway.network /mnt/etc/systemd/network/10-gateway.network
printf '%s\n' gateway-nl-01 > /mnt/etc/hostname
umask 077
mkpasswd -m sha-512 > /mnt/var/lib/gateway/console.hash
test -s /mnt/var/lib/gateway/console.hash
nixos-install --no-root-passwd --no-channel-copy --system "$(readlink -f /etc/gateway-system-sda)"
poweroff
```

## Acceptance

Run [the Debian test](../tests/gateway-debian.py) only inside a fresh
disposable Incus test VM named with a gw- prefix. Extract the verified
bundle under /root/installer. The test takes the exact VM hostname, disk
and new hostname. For example, `python3 gateway-debian.py gw-scsi26 /dev/sda gateway-nl-02`.
It checks corrupt input, an invalid name and cancellation, then confirms
a real destructive installation with a synthetic password. The VM reboots.
Use the instance name as the new hostname to exercise the default.
Repeat with DHCP and with static IPv4 and IPv6, using lab addresses only.
Check the version, root mount, hostname, firewall, `ip link show group 42`,
both default routes, DNS resolution and Tailscale. Compare the network file
before and after a cold boot. Check the WAN offloads and `iperf3 --version`
after both boots. Confirm unused NICs keep their original offload settings
and remain unconfigured.
For upgrades enroll against a disposable Headscale server, record the node
ID and console hash locally, stage a different version and compare both
after a cold boot. Never use production credentials in the lab.
