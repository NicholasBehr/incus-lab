# Offline Incus VM storage test

This test destroys seven dedicated virtual disks. Never use it against physical
host disks. The `vm-disko` output is intentionally bound to the Incus serials
`incus_disk1` through `incus_disk7`; it must not be used on another system.
The test environment and production host are separate.

Build `vm-disko`, `vm-system`, `vm-uki` and (when needed) `vm-boot-tools`
on a Linux builder using `nix build --no-update-lock-file .#OUTPUT`.
For an offline VM, export their requisites with `nix-store --export` and import
with `nix-store --import`. Record the commit and checksums beside that export.
These specialized host tests are local tools, not additional Actions modes.

The test VM configuration
shares the host modules, but overrides disk IDs, host identity, virtual hardware,
and the EFI partition size. It retains the host Lanzaboote configuration. The
separately exported UKI can be hash-enrolled for bootstrap testing; signed-boot
acceptance uses a temporary key hierarchy generated inside the disposable VM.
Neither procedure configures physical-host firmware.

Before invoking Disko, verify the artifact checksums, import the closure into
the offline guest and check every imported root. Verify all seven serials map to
distinct 8 GiB block devices, exclude the guest root disk and its partitions,
and confirm no target pools are imported. Stop immediately on a mismatch. The
script erases the seven devices and mounts the result beneath `/mnt`.

Test pool health and topology, the four ESP mounts, both Incus datasets and
`fast/host/root@blank`. Test root rollback and persistence using marker files,
then export and reimport both pools after a reboot. A direct ZFS test or a
fixture reboot alone is not evidence that the installed host boots, that its
initrd rolls back root automatically, or that physical firmware fallback works.
Those require separate installed-system and physical-host acceptance tests.

For installed-system testing, `vm-system` uses the same host services and ZFS
layout with VM disk IDs and virtio drivers. A test-only UKI hash can be enrolled
in disposable VM firmware, and the system closure installed offline. This does
not configure or verify the physical host firmware or its enrolled keys. Physical UEFI boot, separate
ESP fallback, real NICs, Tailscale enrollment and guest isolation remain
physical-host acceptance work.

## Network and management checks

The flake also runs isolated NixOS VM checks for the host network boundary, real
Tailscale peer discovery on IPv4-only and IPv6-only underlays, mDNS denial, and
Incus client authentication/certificate replacement. See `networking.md` for
coverage and limits. These tests do not require external NICs or tailnet secrets.

For the offline Incus fixture, stage the locked tools and generated nftables
tables, then run `tests/network-policy.py` and `tests/tailscale-discovery.py` with
the generated rules file; run the discovery test again with `ipv6` as its second
argument. Run `tests/incus-management.py` against a disposable running Incus
daemon, passing `modules/nixos/scripts/incus-tailscale.sh`. These scripts require
root and must only run in a disposable VM. They clean up their namespaces and
temporary certificates; delete the task-owned fixture after exporting results.
