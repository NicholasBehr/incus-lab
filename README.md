# incus-lab

Minimal NixOS Incus host for an i5-14500 with 32 GB RAM. Physical networking
uses DHCP; administration uses Tailscale SSH and MagicDNS HTTPS.

No encryption, automatic upgrades, relay, workload projects,
profiles or guests are provisioned by this MVP.

## Layout

- `hosts/incus-lab/`: hardware, identity, Disko layout, boot/root reset and
  the host's Incus storage pools/import dependencies.
- `modules/nixos/base.nix`: common OS, networking, administrator and logging
  configuration, including account/journal persistence.
- `modules/nixos/persistence.nix`: early persistent mounts and common OS identity/state.
- `modules/nixos/incus.nix`: Incus daemon, UI, confinement and daemon persistence.
- `modules/nixos/tailscale.nix`: Tailscale daemon, SSH access and node persistence.
- `modules/nixos/incus-tailscale.nix`: certificate renewal, API binding and forwarding.
- `modules/nixos/scripts/`: small certificate integration.
- `docs/`: installation, access policy, recovery and VM testing.

Modules own their service's persistence. Imports are explicit; there is no
auto-import framework. Add future hosts under `hosts/` and reusable services
under `modules/nixos/`.

## Secure Boot

The host configuration installs signed boot generations with Lanzaboote on all
four ESPs. Firmware enrollment and recovery are manual; Secure Boot is only
enforced after the host firmware is configured with the intended public keys.
See [Secure Boot](docs/secure-boot.md) before installing or migrating.

## Storage and access

Disko provisions the seven by-id devices in `disk-config.nix`. `fast` contains
two mirrored NVMe vdevs; `bulk` is three HDDs in RAIDZ1. Each NVMe has an
independent 2 GiB FAT ESP with signed bootloader, kernel and initrd copies.

`fast/host/root` rolls back to `@blank` in initrd on every boot. `/nix` and
`/persist` survive. Incus owns `fast/incus` and `bulk/incus`; its database is
persisted at `/var/lib/incus`. Never recursively roll back the host parent.

Incus binds to loopback port 8443. Tailscale Serve forwards raw TCP from port
443, preserving client TLS authentication. A root-only systemd service uses
`tailscale cert` and `incus admin update-certificate` to install/renew the
server certificate without custom certificate-copy/restart logic.

OpenSSH is disabled. The firewall permits UDP 41641 for Tailscale transport,
required DHCP/ICMP, and tailnet TCP 22/443. Tailnet policy is authoritative
for SSH/Serve access, including traffic handled in userspace. Neither Incus
nor Tailscale interfaces are globally trusted. No guest bridge exists yet;
guest DNS/DHCP, forwarding/NAT and bridge isolation need explicit configuration
when adding networks. The forwarding firewall is enabled but is not a complete
guest isolation policy.

See [installation](docs/installation.md), [tailnet policy](docs/tailscale.md)
and [recovery](docs/recovery.md) before deploying.

## Validation

Run the same validation locally as in GitHub Actions:

```sh
nix flake check --no-update-lock-file --print-build-logs
```

Checks enforce Nix formatting (`nixfmt`), unused-code linting (`deadnix`),
static analysis (`statix`) and shell linting (`shellcheck`). Every host added
to `hosts` in `flake.nix` also has its complete NixOS system built as a check.
Build checks do not test booting, real disks, firewall behavior, or TLS renewal.

Format Nix files before committing:

```sh
nix fmt
```

Use `nix develop` for the pinned formatter and linters. CI uses the committed
`flake.lock`, has read-only repository permissions, and never deploys or reboots.
Dependency updates are explicit: run `nix flake update`, run the checks, and
commit the updated lock file.

Deploy deliberately with `sudo nixos-rebuild switch --flake .#incus-lab`.
Keep any on-host checkout under `/persist`, since `/etc/nixos` is disposable.
Reboot when required; five boot generations are retained by Lanzaboote. Store garbage
collection is manual for the MVP.

The disk inventory is defined in `hosts/incus-lab/disk-config.nix`, separate
from the shared `modules/nixos/storage/zfs-layout.nix`. The layout requires
four distinct fast disks and three distinct bulk disks and accepts an optional
ESP size for test environments. Changing the inventory does not change the
pool topology or dataset names. Verify device paths before running Disko: it
will erase the supplied disks.

See [VM testing](docs/vm-testing.md) for the disposable storage test and its limits.
