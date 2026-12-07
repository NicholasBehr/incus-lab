# Incus service contract

The host already owns the `fast` and `bulk` ZFS-backed Incus pools, restricted
`prod` and `test` projects, `incusbr0`, and host root rollback. A service adds
declarative guest configuration, persistent volumes, and a Tailscale identity.
Its container or VM root can be replaced. Host `/persist` and guest `/persist`
have different lifecycles; do not change host rollback to implement guest root
rotation.

## Projects and names

| Resource | Example for `immich` |
| --- | --- |
| Production project and instance | `prod`, `immich` |
| Primary custom volume and device | `immich-persist`, `persist` |
| Secondary custom volume and device | `immich-persist-data`, `persist-data` |
| Guest mount paths | `/persist`, `/persist-data` |
| Tailscale hostname | `immich` |

Only non-ephemeral services belong in `prod`. Use `test` for disposable work,
normally with `--ephemeral`; use temporary custom volumes when a test must
exercise persistence. The administrative `default` project is not a workload
project. A test must never attach production volumes or reuse production
Tailscale or backup identity.

Agent Incus certificates are restricted to `test`; they are not granted
production read access. The intended release flow is to build a pinned image
artifact in CI, import and rehearse it in `test`, then hand the same artifact
and its fingerprint to the operator for manual production import and upgrade.
The manual CI `stage_service_images` input builds the reference container and VM
images with metadata, source revision, locked inputs and checksums. Those
reference guests are test-only; production workloads need their own declared
image outputs and release rehearsal. Production
preflight can be run locally by the operator and reviewed through a redacted
report without sharing a production token. GitHub's generated artifacts expire
(after 30 days in this workflow); retain approved payloads, checksums and old
root fingerprints for the full recovery window. Use revision-specific Incus
image aliases, not a moving `latest` alias, in an upgrade plan.

For a disposable `test` instance, an exclusive custom volume may be attached
with `dependent=true` so Incus deletes it with the instance. This is useful for
ephemeral test containers: stopping the container removes both compute and
dependent storage. It is not suitable for production persistence. The flake's
`lib.mkServiceDevices` accepts `project = "test"; dependent = true;` for this
case and rejects dependent production devices. Test fixtures needing independent
volume deletion/recreation behavior can instead use temporary non-dependent
volumes and explicitly clean them up after the test.
An ephemeral test instance is replaced by creating a new instance; stopping it
deletes it, so it is not a candidate for `incus rebuild`.

## Provisioning

1. Define a versioned guest root and its Incus project, type, profile, limits,
   devices, and network configuration. Set `user.service.revision` to the
   immutable declarative source revision so archives record it. Keep the existing project and profile
   budgets in `hosts/incus-lab/incus.nix`.
2. Create `immich-persist` as an Incus custom **filesystem** volume on `fast`.
   Give it an explicit size. Create `immich-persist-data` on `fast` or `bulk`
   only when the service owns data needing independent sizing. Use
   non-dependent volumes (`dependent=false` where supported). Do not use raw
   block devices or ZFS block-mode filesystem volumes.
3. Attach the volumes as disk devices at `/persist` and `/persist-data`. A VM
   device must explicitly set `io.bus=virtiofs`; verify the installed Incus,
   QEMU, and VirtioFS versions before using it. Do not accept 9p fallback.
   `lib.mkServiceDevices` in the flake produces the canonical device names,
   pools, paths, and VM bus setting for a declarative service definition. It
   does not create volumes or inspect live attachments.
4. Provision the root and create declarative mappings from conventional paths
   to persistence, such as `/var/lib/app` to `/persist/state/app` and
   `/var/lib/tailscale` to `/persist/tailscale`. Start applications only after
   validating the actual mount source, filesystem type, and expected volume
   identity. A bare directory at `/persist` is not sufficient. The reusable
   `modules/nixos/guest-persistence.nix` module makes application units depend
   on a mount guard. Set its project, service name, instance type, optional
   secondary volume, and application unit names. Provision each volume with
   a `.incus-service-volume` file containing
   `PROJECT:SERVICE:ROLE:SERVICE-ROLE`, for example
   `prod:immich:persist:immich-persist`. The guard checks the exact mount point,
   marker, and VirtioFS filesystem type for VMs on each application start.
   The marker catches accidental misattachment; it is not an authentication
   mechanism. Host lifecycle tooling must also verify Incus device source,
   pool, volume type, and exclusivity before starting or rebuilding a service.
5. Configure tailscaled inside the guest with state on `/persist`. Bind the
   application to the tailnet interface or enforce guest firewall rules that
   deny LAN and public ingress. Keep the existing controlled egress network.
6. Verify ownership, UID/GID mappings, permissions, ACLs, extended attributes,
   locking, mmap, fsync, database behavior, and workload performance. Run the
   same checks for containers and VirtioFS VMs. Record a workload-specific
   incompatibility for explicit review instead of changing the storage model.

The application owns `/persist` and optional `/persist-data`. `/data` means
external data owned and recovered separately, regardless of size or write
permission. External storage should be read-only unless the application needs
write access. Keep host-managed external datasets outside Incus-owned dataset
trees. Never assume the physical ZFS dataset path from the volume name; resolve
it through Incus and ZFS when operating on it.

## Production upgrade and root rotation

Treat the root image, declarative service revision, application version and
database schema as one release plan. Record the exact old and target revisions,
image fingerprints, required migration steps, health checks, and the expected
compatibility of old code with new persistent data. An upgrade that may modify
`/data` or another external dependency also needs that data owner's separate
recovery plan; the service backup does not cover it.

Use `incus rebuild` as the normal root-rotation mechanism. It replaces the root
and retains the instance's Incus configuration. Stop the instance gracefully
first; never use `--force` to obtain an upgrade stop. A disposable test service
is recreated instead of rebuilt. Keep the same independent production custom
volumes attached, then verify their actual identities and mount paths before
application startup.

Incus permits rebuild only when the instance has **no instance snapshots**.
The default profiles do not schedule instance snapshots. A service MUST NOT
enable a schedule for its disposable root. Instance snapshots do not include
independent custom volumes and a live instance snapshot is not a guaranteed
application-consistent recovery point. Before rebuilding, check for any
manually created instance snapshots; if present, review and remove them
explicitly after confirming the independent recovery point. Custom-volume
snapshots remain usable and do not block rebuild. Capture the owned volumes
while the service is stopped for a consistent recovery point.

### Upgrade procedure

1. Rehearse the target root and representative data migration with synthetic
   `test` resources. Verify database integrity, application behavior, VirtioFS
   semantics if applicable, mount guards, and Tailscale ingress policy. Keep
   production secrets and identity out of test.
2. Confirm the production backup service has produced a recent, complete,
   encrypted recovery point and that restoration has been exercised. Check
   repository access, local snapshot capacity, and the availability of the old
   root image and declarative revision. Record the off-host archive timestamp
   and the maximum data loss it implies. For an incompatible migration, fence
   writes or arrange an off-host archive of the exact pre-upgrade state when
   that loss window is unacceptable. Defer a state-changing upgrade when these
   prerequisites are unmet.
3. Acquire the host-wide lock used by backup and lifecycle operations with
   `incus-backup with-lock -- /path/to/reviewed-upgrade-script`. It refuses
   pending recovery points and retains the lock in the child even if its
   supervisor dies. Failed or interrupted lifecycle commands leave a durable
   marker blocking backup and maintenance until the operator inspects state
   and runs `incus-backup resolve-lifecycle ID`. The upgrade script must not launch another backup command
   while holding this lock. Complete and verify the off-host backup first.
   Record the starting instance state and intended revision. Gracefully stop
   the instance and confirm it is stopped; abort without forcing shutdown if
   it does not stop.
4. Snapshot `/persist` and declared `/persist-data` while the instance remains
   stopped. Use one recovery-point ID, verify the complete snapshot set, and
   retain it for the agreed rollback window. These local snapshots are a fast
   rollback aid, not a substitute for the off-host backup. If the set is
   incomplete, do not rebuild; recover the original running state where safe
   and report the failed preparation.
5. Rebuild the root from the pinned target image. Preserve the Incus devices,
   limits and network configuration. Start the guest with application startup
   guarded by validation that each required mount is the intended independent
   volume. Confirm the guest root contains no authoritative state, then run
   the declared application or database migration.
6. Check database integrity, application health, persistent identity, Tailscale
   access, and denied non-Tailscale ingress. Record the new running revision.
   Preserve an intentionally stopped service's original state unless its
   upgrade plan explicitly includes a controlled start for validation. Release
   the lock only after the upgrade has reached a safe, recorded state.
7. Observe the service for its defined acceptance window and obtain a verified
   post-upgrade backup. Remove pre-upgrade local snapshots only after the
   rollback window and recovery checks are complete; never remove them merely
   to hide a failed upgrade.

### Rollback decision

| Persistent state after upgrade | Recovery policy |
| --- | --- |
| No format or schema change | Rebuild the pinned old root and keep the current volumes after verifying compatibility. |
| Migration explicitly proven backward-compatible | Old-root rebuild may use current volumes only if the specific application and database versions were tested together. |
| Migration incompatible or compatibility unknown | Prefer a forward fix if safe. Otherwise restore **both** owned volumes from the same pre-upgrade recovery point with the matching old root. This discards writes made after that point and requires an explicit operator decision. |

Never roll back just the binary after an unverified database migration. Never
automatically restore persistent snapshots or erase post-upgrade writes. Prefer
restoring into new custom volumes and validating them before cutover; an
in-place restore is a separate, explicitly reviewed operation. If restart or
migration fails, retain the complete pre-upgrade snapshot set and journal the
service's state for recovery. The backup runner must not act on that service
until lifecycle reconciliation is complete. The paired local snapshots capture
the exact pre-migration state; the last off-host archive may be older. State
that difference clearly before choosing a recovery source.

Incus references: [instance rebuild](https://linuxcontainers.org/incus/docs/main/howto/instances_manage/#rebuild-an-instance)
and [custom-volume snapshots](https://linuxcontainers.org/incus/docs/main/howto/storage_backup_volume/#use-snapshots-for-volume-backup).

Service ownership does not require `dependent=true`. Independent custom
volumes can be exclusive to one service while surviving instance deletion,
being snapshotted on their own, and being attached to a freshly provisioned
replacement. Incus dependent volumes instead follow the instance through
snapshot, export and deletion; that conflicts with the recovery contract.

Production Tailscale identity may be restored only after the original instance
is confirmed inactive. A restored test instance must use a new test identity or
remain disconnected. See [tailnet policy](tailscale.md) and
[networking](networking.md) for the existing access boundaries.

## Backup boundary

The unattended host-local backup runs once per eligible production service.
The strict allowlist is its `/persist` filesystem volume, optional
`/persist-data` filesystem volume, and
recovery metadata. The root, `/data`, other external mounts, unrelated custom
volumes, and all `test` or `default` resources are excluded. The backup runner
must inspect expanded devices, including inherited profiles, and reject missing,
duplicate, shared, dependent, wrong-pool, or unsupported mounts. For VMs it
must also reject persistence devices lacking VirtioFS or using unsafe caching.
The implemented runner reports invalid services without touching them and
continues with independently valid services. Any failure makes the overall
run fail, so monitoring must check the unit result as well as archive age.

Host `/persist`, host root, and `/nix` are outside the backup archive boundary.
The host timer runs with local privileges; agent credentials remain restricted
to `test`.

## Current implementation state

The repository has a reusable NixOS guest mount guard and minimal test-only
container and VM configurations under `examples/`. They guard both tailscaled
and a loopback-only HTTP workload, with Tailscale state on `/persist`. They have
Incus image build outputs and are not deployed services. The HTTP service
can be exposed through authenticated Tailscale Serve after a disposable test
identity is enrolled; it has no LAN listener. `tests/incus-reference-rebuild.sh`
checks root replacement against independent `fast` and `bulk` custom volumes
using cached test images. It requires a restricted `test` project and never
touches `prod`. The host-local Rust backup service, verification, retention,
and configurable systemd timers are implemented. See [backup](backup.md) and
the [acceptance ledger](backup-acceptance.md) for executed evidence and remaining
acceptance work. Production enablement and credentials belong to the operator.

## Exclusive VirtioFS mmap

The pinned Incus/VirtioFS combination starts filesystem devices with caching
disabled; without an explicit mmap opt-in, SQLite WAL fails with `ENODEV` on
shared mmap. The host module supplies a narrowly scoped wrapper:

```nix
services.incusExclusiveVirtiofs.services = [
  { project = "prod"; instance = "immich"; devices = [ "persist" "persist-data" ]; }
];
```

Use the canonical device names and guest paths shown above. Only those exact
device directories receive `--allow-mmap`; other instances and external mounts
retain upstream defaults. Apply the host configuration and gracefully restart
the affected VM before validating the workload. Never use `io.cache=unsafe`.
The opt-in is an exclusivity promise: no second guest or live host access may
touch those directories while the VM runs. Restore into stopped volumes;
backup staging accesses separate immutable snapshots. Incus attachment checks
enforce one guest owner at capture, but cannot prevent an administrator from
accessing the live directory directly.

The synthetic VM recovery test verifies SQLite WAL, cross-process locking,
mmap/flush, fsync, ownership, ACLs and xattrs, destroys the originals, and
restores both volumes on `fast`. This proves those tested semantics; each
production database still needs its version-specific migration and workload
performance rehearsal.
