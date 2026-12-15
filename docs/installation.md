# Installation

These are instructions for a new installation, not an automated deployment.
The destructive Disko command erases all seven configured disks.

1. Read `secure-boot.md` and prepare the host keys and firmware recovery plan.
   Boot a current x86_64 NixOS installer in UEFI mode, with Secure Boot disabled
   during initial provisioning.
2. Clone this repository. Review every by-id path against `lsblk -o
   NAME,SIZE,MODEL,SERIAL` and `/dev/disk/by-id/`.
3. Compare `nixos-generate-config --show-hardware-config` with the committed
   hardware baseline. Add required drivers; Disko owns filesystem definitions.
4. Configure the tailnet access policy from `tailscale.md` and verify all local
   prefixes in `hosts/incus-lab/network.nix` against `networking.md`.

## Provisioning

Run from the repository as root on the installer. This uses the pinned Disko input:

```sh
nix --extra-experimental-features 'nix-command flakes' \
  run .#disko -- --mode destroy,format,mount --flake .#incus-lab
zfs list -t snapshot fast/host/root@blank
findmnt -R /mnt
```

If Nix reports `unknown object format 'sha256'` while reading a local Git
checkout, use an explicit path flake reference instead of `.`. For example,
from a checkout at `/tmp/incus-lab`, use `path:/tmp/incus-lab#disko` for
`nix run` and `path:/tmp/incus-lab#incus-lab` for both Disko's `--flake`
argument and `nixos-install --flake`. This avoids Nix's Git reader; it does
not change the selected configuration.

Prepare the Secure Boot key bundle under `/mnt/persist/secureboot` using the
procedure in `secure-boot.md` before `nixos-install`. All four ESPs must be
mounted or the bootloader install will fail closed.

Create the local administrator's password hash outside the Nix store.
`mkpasswd` prompts; do not put a password in command-line arguments:

```sh
install -d -m 0700 /mnt/persist/secrets
nix shell nixpkgs#mkpasswd -c \
  sh -c 'umask 077; mkpasswd -m yescrypt > /mnt/persist/secrets/admin-password'
nixos-install --flake .#incus-lab --no-root-passwd
```

Root's password is locked. `admin` can log in locally and use password-protected
sudo. The hash file must exist before installation, or admin may be locked out.
The administrator home is persistent. Other state survives only where declared.

Before the first reboot, check that `nixos-install` finished successfully,
all four ESPs contain `EFI/BOOT/BOOTX64.EFI`, and both pools are healthy. Then
unmount the target and cleanly export the pools from the installer:

```sh
ls /mnt/boot*/EFI/BOOT/BOOTX64.EFI
zpool status -x
umount -R /mnt
zpool export bulk
zpool export fast
reboot
```

If an unmount or export fails, inspect the mounts and resolve the busy target
before rebooting; do not use `zpool export -f`. If the first boot instead fails
at `Import ZFS pool 'fast'`, boot the installer again. In the observed case,
both pools were online and could be imported without `-f`; importing them
without mounting datasets and then exporting them cleanly allowed the next boot:

```sh
zpool import
zpool import -N fast
zpool import -N bulk
zpool status -x
zpool export bulk
zpool export fast
reboot
```

Check the import output before proceeding. This recovery applies when both
pools are available and healthy; investigate device or pool errors separately.

## Enrollment

After boot, log in locally as `admin`:

```sh
sudo enroll-service enroll tailscale
```

Follow the authorization URL for the declared `tag:incus-host`, approve the node if
required and check that key expiry is disabled. Verify the name is `incus-lab`
without a collision suffix. Its identity survives reboots in persistent state.

Enable MagicDNS and HTTPS certificates in the tailnet, then:

```sh
sudo systemctl restart service-tailscale-activate.service service-tailscale-serve.service
sudo journalctl -u incus-tailscale.service
tailscale serve status
```

The integration runs shortly after boot and every twelve hours, retrying failures
after five minutes. It derives the certificate name from the actual node DNS
name, stages files in a root-only runtime directory, and updates Incus only when
the certificate changes. Failed issuance leaves the installed certificate intact.
Do not enable Funnel or replace raw TCP forwarding with HTTPS termination.

Use `https://incus-lab.<tailnet>.ts.net/ui/`, including the full hostname. The
short MagicDNS name does not match the HTTPS certificate. Enroll each Incus
client separately; the server certificate does not grant client access. For a
new browser certificate, use the UI's Generate flow, download its `.crt` and
`.pfx`, copy only the public `.crt` to the host, and run
`sudo incus config trust add-certificate /path/to/incus-ui.crt`. Import the
private `.pfx` into the browser and restart it before opening the full URL.
For a client that already has a certificate, create a trust token locally with
`sudo incus config trust add <client-name>`. Explicitly specify the full
external HTTPS address during CLI client enrollment if discovery contains
loopback.
Use project-restricted credentials for `prod` and `test`; reserve unrestricted
Incus administrator credentials for host administration.

## Acceptance checks

- Reboot twice. Persistent state and identities must survive; a test file under
  the disposable root must disappear.
- Check both pools with `sudo zpool status`, both Incus storage pools, and scrubs.
- Test booting from each ESP and with one NVMe absent. Power off before removing
  drives. Firmware fallback is hardware-dependent and cannot be proven by CI.
- Verify LAN TCP 22/443/8443 are inaccessible, unauthorized tailnet clients cannot
  use management, and authorized SSH/UI/CLI access works.
- Test certificate replacement, failed issuance, and UI console WebSockets.
- Validate the network policy in `networking.md`, including guest DNS/DHCP,
  WAN egress and denied LAN/same-bridge application traffic. Projects and default
  profiles are provisioned; guest definitions, shutdown and autostart remain separate.
