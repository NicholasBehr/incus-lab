# Bare-metal host operations

Use [installation](installation.md) for a fresh host and firmware enrollment,
[guest deployment](deployment.md) for service releases, and
[service recovery](restore.md) for paired root and data recovery.

## Stage a reviewed host update

Review dependency and migration changes in a PR. Use CI to validate the exact
commit, and run individual checks sequentially on the 4 GiB T3 development
guest as described in [AGENTS.md](../AGENTS.md). The lab can apply
[automatic host upgrades](host-lifecycle.md#automatic-upgrades) after a
complete scheduled night backup. Pause automation before manual maintenance
and inspect any pending operation first.

On the physical host, use the persistent `admin` checkout. Before staging,
require the reviewed revision and a clean worktree including untracked files,
healthy pools, Secure Boot enabled with the intended keys, and four writable
ESPs mounted from the configured devices.

```sh
cd /home/admin/incus-lab
git status --short
git rev-parse HEAD
sudo sbctl status
sudo zpool status
for esp in /boot /boot1 /boot2 /boot3; do findmnt -M "$esp"; done
sudo nixos-rebuild boot --flake path:/home/admin/incus-lab#incus-lab --no-update-lock-file
```

Lanzaboote signs locally with `/persist/secureboot`. The install hook checks
every ESP's mount identity and stops at the first failure. A failure can still
leave some ESPs updated. Repair and rerun staging before rebooting. Disko's
fresh-install mode erases disks and is reserved for a new installation.

Arrange guest shutdown and have KVM available. Reboot deliberately, then run the
[Secure Boot and storage checks](installation.md#5-verify-enforcement-and-finish-setup)
and confirm tailnet SSH, Incus management and denied LAN application access.
Keep the previous working signed generation through acceptance.

## Recover the host

- **Bad generation.** Select a previous signed boot generation. For repairs
  from NixOS installer media, mount the existing `/nix` and `/persist`.
  Initrd rolls back only `fast/host/root@blank` and fails if that snapshot is
  missing or newer root snapshots block rollback. Inspect the root dataset
  before deleting snapshots. Keep parent and persistence datasets outside the
  rollback.
- **Pool import fails on first boot.** Boot the installer. Run `zpool import`
  and verify both pools are available. Import them without mounting datasets
  with `zpool import -N fast` and `zpool import -N bulk`. If `zpool status -x`
  shows healthy pools, cleanly export `bulk` then `fast` and reboot. Investigate
  device or pool errors before continuing. Keep forced import/export out of
  this recovery.
- **Missing ESP or NVMe.** ESP mounts use `nofail` so the host can boot degraded.
  The host has booted under Secure Boot from each ESP and fallen back from
  `/boot3` to `/boot` with one NVMe absent. After reinstalling the same temporarily
  removed drive in its original slot, check SMART and `zpool status -v`, let
  resilvering finish, then run `zpool scrub fast`. Clear historical errors only
  after a clean scrub and hardware checks. For a replacement drive, recreate
  the correct partitions, replace the ZFS member, mount the replacement ESP
  and reinstall boot files with all four ESPs attached. Use partition UUIDs to
  identify firmware entries, which can be renumbered.
- **Tailnet access fails.** Use KVM and the local `admin` account. Inspect DHCP,
  DNS, `tailscale status` and the journals for `tailscaled`, `incus-tailscale`
  and `incus`. To recover a lost admin password, replace
  `/persist/secrets/admin-password` with a new yescrypt hash from installer
  media. SSH and Incus management remain restricted to the tailnet.
- **Total host loss.** Reinstall from the reviewed Git revision. Restore the
  protected signing bundle before installing so existing firmware trust can
  be reused. Re-enroll Tailscale if its state is lost, retire the old node and
  enroll Incus client trust on the rebuilt host. Surviving datasets alone do
  not contain the Incus database. Use the separate Borg recovery credentials
  and [service restore procedure](restore.md) to reconstruct services with
  their matching root images. Reattach externally managed data separately.
  Service archives exclude host `/persist`, the host root and `/nix`. Keep
  host recovery material independently. [Backup scope](backup.md)

Keep known-good boot generations and recovery media able to import the pools.
Check compatibility before upgrading ZFS pool features.

## Check bulk disk standby

The [udev rule](../hosts/incus-lab/hdd-spindown.nix) matches the three HDD
serials from [the Disko inventory](../hosts/incus-lab/disk-inventory.nix) and
applies `hdparm -S 180` on disk discovery, a 15-minute ATA idle timeout. After
booting a reviewed generation, verify the serials and query each inventory
drive using `udevadm info --query=property --name=DISK` and
`sudo hdparm -C DISK`. Leave `bulk` idle for 15 minutes, then query again and
expect `standby`. Avoid SMART scans, pool inspection and file reads during that
interval. If a drive stays active, check for workload I/O before changing the
timeout.
