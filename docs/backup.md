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
capture and partial failure. The backend in those tests is mocked; the
production CLI does not yet connect the state machine to Incus. No timed
backup can run yet.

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

The backup runner must still connect capture to the Incus CLI, resolve and
verify backing ZFS datasets, coordinate with root rotation, expose immutable
snapshot contents, create and verify an encrypted Borg archive, and reconcile
interrupted work without deleting complete pending snapshots. Runtime mount
checks, repository credentials, retention, verification, and restoration remain
unimplemented.

No production credentials belong in Git or Nix store paths. Testing must use
disposable Incus, ZFS, and Borg resources, including a synthetic Borg SSH server.
The complete backup and restore acceptance suite has not run.
