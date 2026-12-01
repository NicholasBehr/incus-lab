# Offline Incus VM storage test

This test destroys seven dedicated virtual disks. Never use it against physical
host disks. The `vm-disko` output is intentionally bound to the Incus serials
`incus_disk1` through `incus_disk7`; it must not be used on another system.
The test environment and production host are separate.

The manually dispatched CI job with `stage_disko=true` builds the generated
Disko script, VM system and VM UKI using the committed flake lock and uploads
their transitive runtime closures as an artifact. The test VM configuration
shares the host modules, but overrides disk IDs, host identity, virtual hardware,
the EFI partition size, and boot loader. Its hash-enrolled UKI is for testing;
it does not enable Secure Boot on the physical GRUB installation.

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
layout with VM disk IDs, virtio drivers and a test-only UKI bootloader. The
CI-produced UKI hash can be enrolled in disposable VM firmware for Secure Boot
and the system closure installed offline. This does **not** enable or verify
Secure Boot for the production GRUB configuration. Physical UEFI boot, separate
ESP fallback, real NICs, Tailscale enrollment and guest isolation remain
physical-host acceptance work.
