# Production backup implementation status

The repository currently provides a read-only `incus-backup plan` command. It
does **not** create backups, stop instances, snapshot volumes, contact BorgBase,
or enable a systemd timer. Do not rely on it as protection for production data.

The intended runner is a host-local, unattended systemd oneshot triggered by a
timer. Each run covers all eligible `prod` services. Host `/persist`, host root,
and `/nix` are excluded. The schedule and credentials belong to the host service,
not to an agent token.
`modules/nixos/incus-backup.nix` provides the service and timer definitions,
with a default daily schedule of 02:00 in the host timezone (`Europe/Zurich`).
The `schedule` option accepts a systemd calendar expression. `Persistent=true`
causes a missed run to start after the timer becomes active again. The module is
imported by the host but disabled; enabling it requires a completed package
with an `incus-backup run` command. The current package only implements `plan`,
so no timed backup can run yet.
Host recovery therefore follows the Git-based rebuild procedure in
`recovery.md`. Secure Boot material and Borg recovery credentials need their
separate off-host recovery copies; new host and tailnet identities can be
enrolled during reconstruction.

The Rust library now includes a recovery journal store. It uses an exclusive
filesystem lock, creates journals before side effects, synchronizes each
temporary file and directory, and atomically replaces phase records. Journal
validation binds one recovery point to the canonical `/persist` volume and
optional `/persist-data` volume. Incomplete or corrupt records fail closed.
The host declares `/var/lib/incus-backup` persistent across root rollback. The
Rust library now has a snapshot capture state machine. It checks instance
identity and exclusive volume attachment, writes the journal before stopping a
running service, verifies it is stopped, snapshots every declared volume, then
resumes only a service that was running. A stopped service stays stopped. If
capture fails, the journal and any completed snapshots remain, and the service
stays stopped for explicit reconciliation. Tests cover successful two-volume
capture and partial failure. An Incus CLI backend now uses explicit project
scope, validates each volume's exclusive attachment, and creates snapshots
without reuse or automatic expiry. Remote access in this backend is restricted
to `test`; production access is host-local only. The restricted test token does
not reveal pool configuration, so its live test checks the ZFS driver and volume
properties but cannot prove inherited `zfs.block_mode`. The host-local
production path requires that configuration. The production `run` command is
still absent and no timed backup can run yet.

`tests/incus-live-capture.sh` has been run against the restricted `lab-test`
project for a container with both volumes on `fast` and a VirtioFS VM split
across `fast` and `bulk`. Both were stopped, snapshotted, and restarted by the
Rust state machine. Fresh test volumes copied from each snapshot retained the
pre-restart file contents, including a `bulk` to `fast` copy. The test cleaned up
its own instances and volumes. Run it with:

```sh
cargo build --locked --manifest-path packages/incus-backup/Cargo.toml --example capture-test
bash tests/incus-live-capture.sh lab-test CONTAINER_IMAGE_FINGERPRINT VM_IMAGE_FINGERPRINT \
  packages/incus-backup/target/debug/examples/capture-test
```

The library also has a Borg 1 archive step. It requires a private staging
directory with a matching manifest, configured and expanded Incus metadata,
and only the declared snapshot trees. It rejects repositories without Borg
encryption, checks the committed archive's paths and manifest, and advances
the journal to `archived` only after verification. If Borg committed before a
crash, the same recovery point can recognize and verify that archive on retry.
Local tests initialize disposable encrypted Borg repositories, extract both
volumes, verify exclusions, and exercise that retry path. A host-local staging
adapter now resolves each Incus volume's mounted ZFS dataset, verifies the
named snapshot and GUID, mounts it read only, gathers scoped Incus metadata,
and writes the recovery manifest. It unmounts after archiving. On retry, it
only clears a stale stage whose mounts match the journal; an unexpected mount
is left untouched and fails the run. The production `run` command still does
not connect discovery, capture, staging, and Borg.

A disposable VM in the outer `test` project now runs this repository's NixOS
`backup-lab` host configuration. It uses loop backed `fast` and `bulk` ZFS
pools on an ext4 VM disk and a synthetic inner `prod` project. The host-local
Rust backend captured both volumes of a container and a VirtioFS VM. The test
mounted the resulting ZFS snapshots read only, created encrypted Borg
archives, and restored data into fresh Incus volumes and guests. For the VM
exercise, the original synthetic VM and volumes were deleted after the archive
was verified, and `/persist-data` was restored from `bulk` onto `fast`. Both
restored markers were read from the new VM. A further test used a synthetic
Borg server in the nested `test` project, a pinned SSH host key, a restricted
`borg serve` command, and an encrypted repository. The managed staging adapter
archived over SSH and both markers were extracted from that remote archive.
All credentials in the lab were disposable.
See [backup-testing.md](backup-testing.md) for the disposable host-lab procedure.

## Read-only plan

Build the `incus-backup` flake package on a Linux builder, then run:

```sh
incus-backup plan
```

The command queries the local Incus daemon for `prod` instances only. Its JSON
output lists each instance's included persistence volumes, excluded disks, and
contract violations. It exits unsuccessfully if a query fails or any instance
violates the checked rules. It does not access `test` or `default` instances.

The checked rules include production project classification, non-ephemeral
lifecycle, running or stopped status, expanded device availability, exactly one
`/persist` mount on `fast`, optional `/persist-data` on `fast` or `bulk`, and
explicit VirtioFS for VM persistence. Included devices must refer to independent
Incus custom filesystem volumes in a ZFS pool, with a single recorded owner.
Root and external devices are excluded. Nested disks under the persistence
paths are rejected until the archive implementation can prove safe traversal.

The planner queries Incus's structured API. It uses `--force-local`, explicit
argument arrays, and a fixed `prod` project query. It does not print expanded
guest configuration, which could contain secrets. Its JSON result is a plan,
not a recovery manifest or proof that a dataset is accessible.

## Required work before production backup

The backup runner must still connect production discovery to capture, staging,
and Borg, coordinate with root rotation, and reconcile interrupted capture
without deleting complete pending snapshots. Production credential wiring,
retention, periodic verification, and automated restoration remain
unimplemented. The synthetic SSH test proves the Borg adapter can use an SSH
repository; it does not provide the production key and passphrase lifecycle.

No production credentials belong in Git or Nix store paths. Testing must use
disposable Incus, ZFS, and Borg resources, including a synthetic Borg SSH server.
The complete backup and restore acceptance suite has not run.
