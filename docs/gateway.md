# Standalone gateway

The gateway is an x86_64 NixOS Tailscale exit node. For the Dutch exit,
confirm physical placement in the Netherlands, private VPN permission,
traffic limits, public IP and rescue access before ordering.

Use the **same `gateway-install` command** for both operations.

| Operation | What happens |
| --- | --- |
| Upgrade | Stages a NixOS generation. Keeps the hostname, console password and Tailscale keys. Reboot manually. |
| Fresh install | **Erases every partition on the selected disk**, installs NixOS and reboots. Choose a hostname and password and enroll a new node. |

There is no scheduled upgrade, Kafka consumer or backup requirement.
Keep a working provider console and rescue path. The installed gateway has
no SSH server. An upgrade can interrupt forwarding at reboot.

## Get a release

The [workflow](../.github/workflows/build-gateway.yml) builds the installer
and recovery ISO for gateway PRs. A change to [VERSION](../hosts/gateway/VERSION)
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

The installer mounts the compressed store locally, imports the selected
system into Nix and prepares the next GRUB boot. It does not partition the
disk or activate the new system in the running session. A failed upgrade
never triggers an erase. Repeating a staged or current release is a no-op.
If a different generation is pending, inspect it first.

Run `systemctl reboot` when ready. Verify `cat /etc/gateway-version`,
`hostname`, `systemctl --failed`, `tailscale status` and forwarding from an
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
disk and a DHCPv4 uplink. Allow 2 GB free for download, extraction and
staging. Use a Linux root shell with systemd, kexec support, coreutils,
iproute2, util-linux, curl and tar. The current layout expects plain GPT
ext4 root and one DHCPv4 default route on an en* or eth* interface.
Static addressing, LVM, encrypted roots and NVMe require different
configuration. Do not bypass a failed preflight by renaming devices.

1. Review the disk and type `INSTALL` to proceed. Enter a unique lowercase
   DNS label such as `gateway-nl-01` and a strong console password twice.
2. Check the disk again. The final confirmation includes its path and
   hostname, for example `ERASE /dev/vda gateway-nl-01`. SSH disconnects
   at kexec. Follow the provider console until the installed login prompt.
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

```sh
/etc/gateway-disko-sda
install -d -m 0700 /mnt/var/lib/gateway
install -d /mnt/etc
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
Check the version, root mount, hostname, firewall, DHCP and Tailscale.
For upgrades enroll against a disposable Headscale server, record the node
ID and console hash locally, stage a different version and compare both
after a cold boot. Never use production credentials in the lab.
