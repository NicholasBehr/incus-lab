# One Incus host generation for NVMe and VirtIO

This experiment separates a Disko installation plan from a single x86_64
NixOS system. It is outside the production flake outputs. Run on Linux with
Nix flakes, Python 3 and cpio available. QEMU uses software emulation, one
CPU, 1 GiB RAM, no NIC and a fresh temporary disk per boot.

```sh
python3 tests/shared-host/boot.py
```

The [deployment compiler](../../docs/deployment-contract.md) supplies the two
installation plans. Its runtime and provisioning views stay outside the system.

## What the test proves

1. Evaluate the two synthetic disk inventories separately. Their Disko
   derivations differ. Both must supply the same mount devices and filesystem
   types as the common system. The test compares the evaluated system
   derivation, output path, initrd and appender. It builds only the boot
   inputs. It never runs Disko.
2. Keep the ZFS ID outside the common initrd. The pinned NixOS ZFS module
   requires a non-null host ID, so the experiment disables the generated
   initrd file and replaces the stage-two source. The NixOS initrd appender
   reads four little-endian bytes from the installation at /persist/hostid.
   The test redirects that one source to a temporary directory, checks that
   a missing file fails and appends a different ID for each boot.
3. Boot the same kernel and base initrd twice. An extra test-only cpio
   supplies systemd hooks around the existing import and reset units.
   Before import, check the observed ID via the serial log, create and
   export a disposable fast pool with the host datasets and a blank root
   snapshot. After the real import and reset, verify that the root marker
   disappeared and the persistence marker survived. Power off in stage one.

## Where the boundary falls

The reusable artifact is the NixOS system generation. The installed boot
image depends on the local ID and signing keys. Keep the ID stable across
generations and make it available before importing the root pool. Reading
it from mounted persistence during early boot would be circular. The ID is
public. Private signing keys must stay out of the initrd.

Both installation plans still assume the current seven-disk layout, four
EFI mount points and stable partition labels. The two single-disk QEMU
fixtures exercise storage drivers and ZFS semantics only. Before supporting
other layouts, separate EFI discovery and validation from the current
four-mount signing hook. Validate unique device ownership and reject
ambiguous labels before writing any ESP.

The experiment uses synthetic fixed budgets and disables enrollment,
synchronization, events and backup. The current enrollment service requires
a build-time hostname. The platform manifest, backup trust binding and
Incus preseed also consume build-time site settings. They need validated
local configuration before this can become a deployed host.

## Remaining acceptance

Validate nonzero four-byte identities at installation and compare them with
persistent state after import. Exercise local signing, all ESPs, firmware
boot, stage-two identity, reboot and recovery on disposable infrastructure.
Test an absent or mismatched installation profile and ensure it cannot
enable privileged operations. Retain independent physical hardware checks.
