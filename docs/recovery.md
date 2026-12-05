# Recovery

Keep the configuration repository and guest backup credentials outside the host.
No encryption or automated host-state backup is configured. Secure Boot requires
the separately provisioned and backed-up keys described in `secure-boot.md`.

For a bad deployment, choose a previous signed boot generation or boot NixOS installer
media. Mount `/nix` and `/persist` before repairs. Root reset deliberately fails
if `fast/host/root@blank` is missing. Do not recursively roll back parent datasets.
Newer root snapshots can block the nonrecursive rollback; investigate before
deleting them. Do not garbage collect known-good generations before testing boot.

ESP mounts use `nofail` so an absent NVMe does not block degraded boot. All four
ESPs must be mounted when updating boot files. After replacing a disk,
recreate its correct partitions, replace the ZFS member, mount the replacement
ESP and reinstall boot files. Never rerun Disko's fresh-install destructive mode
to repair an existing pool. Avoid pool feature upgrades that old recovery media
or boot generations cannot import.

The four NVMe ESPs were boot-tested individually under Secure Boot. With the
NVMe holding `/boot3` absent, firmware fell back to `/boot`, the `fast` pool
imported degraded and the host started normally. After shutting down and
reinserting that same drive in its original slot, ZFS automatically resilvered
it and the firmware recreated its boot entry with a new number. Check the
partition UUID rather than relying on an old EFI boot entry number. For a
temporarily removed drive that rejoins, inspect SMART and `zpool status -v`,
then run `zpool scrub fast` and wait for completion. Only after a clean scrub
and no hardware fault should `zpool clear fast` reset historical error counters.
Do not use this reinsert procedure for a failed or replaced disk.

For total loss, reinstall from Git, create a new administrator password, enroll
Tailscale again, remove the old node, issue a new certificate and re-enroll Incus
clients. Recreate guest definitions and restore their in-guest backups. The MVP
does not define those guests yet. Surviving Incus datasets without its database
are not a complete server definition; recovery tooling may help, but the baseline
plan is recreation and restoration.

For access failure, use the local administrator and sudo. Inspect physical DHCP,
DNS, `tailscale status` and journals for `tailscaled`, `incus-tailscale` and `incus`.
A lost administrator password can be replaced as a hash file from recovery media.
There is no automatic fallback exposing OpenSSH or Incus on the LAN.

Guest image replacement must retain the separate `/data` disk and migrate or
restore `/persist` if it lives on the system disk. A disposable root does not
make all system-disk contents disposable.
