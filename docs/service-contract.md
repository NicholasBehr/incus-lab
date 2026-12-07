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
   devices, and network configuration. Keep the existing project and profile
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
   identity. A bare directory at `/persist` is not sufficient.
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

## Root rotation

Build and validate a replacement root from a recorded service revision. Acquire
the same per-service lock used by backup, gracefully stop the instance, and
capture pre-upgrade volume snapshots if appropriate. Replace or recreate only
the root; never automatically delete custom persistent volumes. Reattach the
original volumes, network configuration, and external data devices, then start
the service. Verify the mount identities, application health, and Tailscale
identity. A rollback after database migration may require the matching old
application version and restored persistent state, not just an older root.

`incus rebuild` is a suitable root-rotation path when its prerequisites are
met: it replaces the root while retaining instance configuration. Stop the
instance gracefully first; do not use `--force`. Incus requires an instance to
have no snapshots before rebuilding. The current `prod` default profile creates
daily instance snapshots, so using rebuild requires a separately reviewed
snapshot-policy migration and removal of existing instance snapshots. Do not
delete those snapshots automatically as part of rotation.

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

The production backup unit is a service instance. The strict allowlist is its
`/persist` filesystem volume, optional `/persist-data` filesystem volume, and
recovery metadata. The root, `/data`, other external mounts, unrelated custom
volumes, and all `test` or `default` resources are excluded. The backup runner
must inspect expanded devices, including inherited profiles, and reject missing,
duplicate, shared, dependent, wrong-pool, or unsupported mounts. For VMs it
must also reject persistence devices lacking VirtioFS. The backup service is
planned for a later implementation stage and has not yet been implemented.

## Current implementation state

This document defines the contract for future services. The repository does not
yet provision a reference container or VM, enforce guest mount guards, or run
the production backup service. Do not treat these instructions as evidence of
successful production validation.
