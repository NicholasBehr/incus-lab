# incus-lab

Minimal NixOS Incus host for an i5-14500 with 32 GB RAM. Physical networking
uses DHCP; administration uses Tailscale SSH and MagicDNS HTTPS.

Disk encryption, unattended host upgrades, relay and production guests are not provisioned.
Restricted `prod` and `test` projects share a controlled egress network.
See the [service contract](docs/service-contract.md) and
[Incus defaults](docs/incus.md) for persistence, resource budgets and workload lifecycle.
The [reference service gate](docs/reference-service.md) records the current
container and VM rebuild test and its limits.

## Repository layout

| Path | Purpose |
| --- | --- |
| `flake.nix` and `flake.lock` | Define the host, VM build outputs, checks and development shell, and pin their inputs. |
| `hosts/incus-lab/default.nix` | Select modules for this machine and set its hostname, timezone, ZFS host ID and NixOS state version. |
| `hosts/incus-lab/{hardware-configuration,boot,disk-inventory,hdd-spindown,zfs}.nix` | Describe physical hardware, signed boot, the physical disk inventory, HDD standby timer, and ZFS import, scrub and root rollback. |
| `hosts/incus-lab/{incus,network}.nix` | Select Incus pools, project budgets and profiles, and declare local network prefixes. |
| `modules/nixos/{base,persistence}.nix` | Configure host accounts, logging, early mounts and persistent OS state. |
| `modules/nixos/{incus,tailscale,incus-tailscale}.nix` | Configure each daemon and its persistent state, then connect the Incus API to the tailnet. |
| `modules/nixos/incus-backup.nix` | Configure host-local service backups, verification and separate maintenance timers; production enablement is manual. |
| `modules/nixos/scripts/incus-tailscale.sh` | Install the tailnet certificate in Incus and configure TCP forwarding. |
| `modules/nixos/networking/{uplink,incus,policy}.nix` | Configure the physical uplink, guest bridge and firewall boundaries. |
| `modules/nixos/storage/zfs-layout.nix` | Turn a disk inventory into the shared Disko pool and dataset layout. |
| `lib/service-devices.nix` | Generate canonical Incus persistence devices for a service definition. |
| `examples/reference-{container,vm}.nix` | Minimal NixOS guest configurations with guarded persistence, persistent Tailscale state and a loopback-only read-only service. |
| `packages/incus-backup/` | Build the Rust Incus/ZFS/Borg backup, recovery, retention and lifecycle runner. |
| `tests/{network-policy,incus-management}.nix` | Define NixOS VM checks. The matching Python files exercise the firewall and Incus API. `tailscale-discovery.py` exercises peer discovery in the network VM. |
| `tests/service-devices.nix` | Check service mount paths, pools and VM VirtioFS declarations during Nix evaluation. |
| `tests/{guest-persistence,reference-http,reference-guests}.nix` | Check service startup guards, the loopback workload and both reference guest definitions. |
| `tests/storage-layout.nix` | Check the disk layout and invalid inventories during Nix evaluation. |
| `tests/{vm-host,vm-storage}.nix` | Supply overrides for the installed-host VM and a storage-only configuration for disposable VM disks. |
| `.github/workflows/{ci,update}.yml` | Validate the locked configuration and propose input updates. |
| `docs/` | Installation, Secure Boot, networking, Incus, Tailscale, updates, recovery and VM testing guides. |

### Adding hosts and service containers

For a new physical host, compose its imports in `hosts/<name>/default.nix` and
register it in the flake's `hosts` set. The installed-host test VM extends
`hosts.incus-lab`, so changes to the production module list also reach that VM.

When the first production NixOS service is added, put its guest configuration in
`containers/<name>/default.nix`. Keep its Incus project, NICs and volumes in
the host configuration. Extract service settings shared by multiple guests into
`modules/nixos/` and import them explicitly. The current `base.nix` expects a
host administrator account and an impermanent root with `/persist`. A guest
should select the account and storage policies its workload needs. Both
containers and VMs must follow [AGENTS.md](AGENTS.md) and the
[service contract](docs/service-contract.md). The reference guest modules are
test-only examples with pinned container and VM image build outputs. They do not
create Incus instances. The [backup runner](docs/backup.md) captures, archives,
verifies and retains service persistence; production deployment remains disabled.
See [restore](docs/restore.md), [test evidence](docs/backup-acceptance.md), and
[virtual-host testing](docs/backup-testing.md).

## Secure Boot

The host configuration installs signed boot generations with Lanzaboote on all
four ESPs. Firmware enrollment and recovery are manual; Secure Boot is only
enforced after the host firmware is configured with the intended public keys.
See [Secure Boot](docs/secure-boot.md) before installing or migrating.

## Storage and access

Disko provisions the seven by-id devices in `disk-inventory.nix`. `fast` contains
two mirrored NVMe vdevs; `bulk` is three HDDs in RAIDZ1. Each NVMe has an
independent 2 GiB FAT ESP with signed bootloader, kernel and initrd copies.
The three bulk HDDs get a 15 minute ATA standby timer through udev rules matched
by serial number. The timer is reapplied when a disk appears; actual spindown
depends on whether ZFS and guests leave the pool idle. See
[HDD spindown](docs/hdd-spindown.md) for physical-host verification.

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
nor Tailscale interfaces are globally trusted. The guest bridge provides DNS/DHCP
and WAN egress, with separate routed and same-bridge isolation. See [network policy](docs/networking.md) for the explicit
Tailscale transport exception and configurable local prefixes.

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
Dedicated VM checks test firewall behavior, real Tailscale discovery and local
Incus certificate handling. Physical boot/disks and live tailnet HTTPS issuance
remain separate acceptance checks.

Format Nix files before committing:

```sh
nix fmt
```

Use `nix develop` for the pinned formatter and linters. Validation CI uses the
committed `flake.lock` and read-only repository permissions. The separate update
job can publish dependency PRs and dispatch CI. Neither deploys or reboots the
physical host. Updates can also be proposed manually with `nix flake update`.

Stage reviewed updates using the [Secure Boot update procedure](docs/updates.md).
GitHub CI proposes dependency updates; signing stays on the host.
Keep any on-host checkout under `/persist`, since `/etc/nixos` is disposable.
Reboot when required; five boot generations are retained by Lanzaboote. Store garbage
collection is manual for the MVP.

The disk inventory is defined in `hosts/incus-lab/disk-inventory.nix`, separate
from the shared `modules/nixos/storage/zfs-layout.nix`. The layout requires
four distinct fast disks and three distinct bulk disks and accepts an optional
ESP size for test environments. Changing the inventory does not change the
pool topology or dataset names. Verify device paths before running Disko: it
will erase the supplied disks.

See [VM testing](docs/vm-testing.md) for the disposable storage test and its limits.
