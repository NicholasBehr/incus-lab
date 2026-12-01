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

## Enrollment

After boot, log in locally as `admin`:

```sh
sudo tailscale up --ssh --accept-routes=false --netfilter-mode=off
```

Follow the authorization URL, assign `tag:incus-host`, approve the node if
required and check that key expiry is disabled. Verify the name is `incus-lab`
without a collision suffix. Its identity survives reboots in persistent state.

Enable MagicDNS and HTTPS certificates in the tailnet, then:

```sh
sudo systemctl restart incus-tailscale.service
sudo journalctl -u incus-tailscale.service
tailscale serve status
```

The integration runs shortly after boot and every twelve hours, retrying failures
after five minutes. It derives the certificate name from the actual node DNS
name, stages files in a root-only runtime directory, and updates Incus only when
the certificate changes. Failed issuance leaves the installed certificate intact.
Do not enable Funnel or replace raw TCP forwarding with HTTPS termination.

Use `https://incus-lab.<tailnet>.ts.net/ui/`. Enroll each Incus client separately;
the server certificate does not grant client access. Create a trust token locally
with `sudo incus config trust add <client-name>`. Explicitly specify the full
external HTTPS address during client enrollment if discovery contains loopback.
Use project-restricted credentials for `prod` and `testing`; reserve unrestricted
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
