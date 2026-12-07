# Production backup implementation status

The repository provides `incus-backup plan` and an unattended `incus-backup run`
command. The runner has passed synthetic NixOS host tests, but the production
timer is disabled and retention and full recovery checks are incomplete. Do
not rely on it yet as protection for production data.

The intended runner is a host-local, unattended systemd oneshot triggered by a
timer. Each run covers all eligible `prod` services. Host `/persist`, host root,
and `/nix` are excluded. The schedule and credentials belong to the host service,
not to an agent token.
`modules/nixos/incus-backup.nix` provides the service and timer definitions,
with a default daily schedule of 02:00 in the host timezone (`Europe/Zurich`).
The `schedule` option accepts a systemd calendar expression. `Persistent=true`
causes a missed run to start after the timer becomes active again. The module is
imported by the host but disabled. It accepts an SSH repository URL and three
host-local files for the Borg passphrase, SSH private key, and pinned SSH host
key. Systemd loads those files as credentials at service start; no secret
content is placed in a Nix store path. The Borg passphrase is read through
`BORG_PASSCOMMAND`, and SSH runs with strict host-key checking. Borg 1 supports
these environment variables, and systemd expands `%d` to the per-unit
credential directory in environment settings. [Borg environment variables](https://borgbackup.readthedocs.io/en/stable/usage/general.html), [systemd credentials](https://freedesktop.org/software/systemd/man/latest/systemd.exec.html).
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
production path requires that configuration.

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
is left untouched and fails the run. The `run` command now validates every
`prod` service and the encrypted Borg repository before capture, replays
complete pending recovery points, then captures and archives each service under
one journal lock. It refuses partial capture journals for explicit
reconciliation. Completed archives and host snapshots are retained; automatic
retention is not implemented yet.

`incus-backup verify` acquires the same journal lock and runs Borg 1
`check --verify-data` against the encrypted repository. This reads archive
metadata and data for integrity without repair or pruning. A separate weekly
systemd timer defaults to Sunday 03:00, and `verificationSchedule` accepts a
systemd calendar expression. It uses the same host-local credentials as the
backup unit. The full data check can take a long time as the repository grows;
the lock prevents it from overlapping the backup runner. [Borg check](https://borgbackup.readthedocs.io/en/stable/usage/check.html).

If a journal remains in `quiescing`, inspect the service state and each named
snapshot before taking any further backup. The runner leaves the partial set
untouched and stops. A service may have run between snapshots, so the existing
snapshots cannot automatically be treated as a consistent set. An operator
must decide whether to preserve the partial point for recovery or discard it
and take a new clean-shutdown capture. There is no automatic deletion path for
these journals or snapshots yet.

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
The NixOS systemd oneshot was also activated through a VM-only test overlay.
It loaded synthetic credentials from outside the Nix store, archived both a
running fast/bulk container and a stopped fast/fast container, and kept the
stopped container stopped. A failed first attempt revealed that Incus unmounts
custom volumes of stopped guests. Dataset resolution now uses the ZFS pool
identity from Incus and cross-checks any live mount. The next run replayed the
stopped service's complete snapshot set and both marker files were extracted
from its SSH Borg archive. The committed host leaves the timer disabled.
The same oneshot also backed up a running PostgreSQL 17 container with
`/persist` on `fast` and its data directory under `/persist-data` on `bulk`.
After the backup, a row changed from `A` to `B` in the original database.
The archived PostgreSQL data was restored into a fresh container with both
volumes on `fast`. PostgreSQL started and returned `A` from the recovered
database, while the original still returned `B`; the `/persist` marker was
also recovered. This tests a clean shutdown database backup and a pool
relocation, not an online database snapshot.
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

Before production use, the runner must coordinate with root rotation,
reconcile partial capture after interruption, implement bounded retention for
remote archives and host snapshots, validate scheduled full verification, and complete
automated restoration tests. A manual PostgreSQL recovery test passed, but
database recovery across schema upgrades remains to be tested. Actual production
credentials and their off-host recovery copies are not provisioned. The timer
remains disabled until those gates pass.

No production credentials belong in Git or Nix store paths. Testing must use
disposable Incus, ZFS, and Borg resources, including a synthetic Borg SSH server.
The complete backup and restore acceptance suite has not run.
