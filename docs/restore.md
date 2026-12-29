# Recover a service

For an enrolled service use `backup restore NAME --list` from the host or
workstation. Run `backup restore NAME --plan` to select and inspect a point.
Repeat without `--plan` to approve the restore. The host reads the active
repository with its restricted writer. Matching rolling snapshots and
archives appear together. A usable local snapshot takes precedence. If the
snapshot is unavailable choose the matching Borg point. Inspect any identity
mismatch before proceeding. A local-only shutdown point cannot fall back to
a different capture. An explicit local point can be inspected with
`backup restore NAME POINT --plan` even if the remote catalog is offline.
Use `backup restore NAME --latest --plan` for the latest completed backup
of the current deployment. To pin the selection, use the printed point
name. A rolling point requires matching snapshot GUIDs, volume layout
and image. The local set is pinned against eviction during the safety backup.

To select a specific enrollment use `backup restore NAME ARCHIVE SERVICE_ID --plan`.
Review the plan before repeating without `--plan`. Keep administrative
credentials on the workstation. After host loss or writer revocation follow
the [blank-host recovery runbook](backup-host-recovery.md).

## Lower-level recovery

Use `deploy-guest` to import images, create services, rotate roots or remove
live services. Restore reads the pinned service declaration using the same
`/etc/deploy-guest.json` checkout and fetch account as deployment.

`backup-guests restore` handles local ZFS recovery and off-host Borg archives,
including reconstruction after deleting the instance, its volumes or its host.
`restore prod --list` prints a unified newest-first overview; `restore prod NAME`
opens the picker. A local `pre-upgrade-*` or `pre-rollback-*` point requires its
complete canonical volume set and retained image. Detached or incomplete local
points remain visible for inspection. Borg points use separate operator recovery
credentials. Explicit point selection never substitutes a different recovery point.

For disposable guests, `backup-guests restore test NAME POINT` accepts local
lifecycle snapshots only. It never opens a Borg repository.

Run `backup-guests restore prod` as the operator on the Incus host. The picker
combines retained local ZFS points and authenticated Borg metadata, including
deleted services and backups from another host, newest first. Select
the source host carefully when the same service name occurs more than once.
The CLI restores the original service name; it does not clone a production
identity into `test` or run two copies of a Tailscale identity.

For the unscoped picker without a service name, supply **separate recovery access** in a private terminal. This mode requires explicit credentials. Configure Borg's normal
`BORG_REPO` (or a single-line SSH URL file in `BORG_REPO_FILE`),
`BORG_PASSCOMMAND`, and `BORG_RSH` using your recovery key and pinned host key.
Keep passphrases and private keys out of command arguments, shell history and
recorded terminals. Preserve these environment variables when invoking sudo;
credential file paths must be readable by root. Borg and SSH are bundled with
`backup-guests`.

```sh
sudo --preserve-env=BORG_REPO,BORG_PASSCOMMAND,BORG_RSH backup-guests restore prod
```

An explicit Borg archive selection reads the requested archive directly,
validates its full layout and checks service identity. The approved plan binds
the repository, data archive and retained image IDs. A fresh read under the
lifecycle lock checks them again before restore. The command closes the planning
worker before approval and uses a new credential context for apply. After
the mandatory post-restore backup restarts the guest, the CLI checks the
application health commands again before returning success.

For a repeatable selection or inspection without mutation:

```sh
sudo --preserve-env=BORG_REPO,BORG_PASSCOMMAND,BORG_RSH \
  backup-guests restore prod SERVICE ARCHIVE --plan
```

`backup-guests history --json` prints Borg recovery points as JSON. Catalog discovery
checks manifests and image references; it is not a full data verification. Apply
runs Borg data checks on the selected data archive and any downloaded image
archive before changing an existing instance. An independently validated local
image can also be used when the off-host image copy is missing. The plan shows
the capture time, revision, image source, volume destinations, retained resource
names and data-loss warning. Apply displays pool availability and asks one yes/no
question. Piped input is
refused; `--yes-data-loss` explicitly approves noninteractive recovery. That
approval acknowledges fencing the original identity on **all other hosts**.
The CLI can stop the local original, but cannot fence a lost or disconnected host.

The matching root comes from the local Incus image store or its separately
retained encrypted image archive. Downloads are checked against the original
Incus SHA-256 fingerprint before import. Image properties assigned after building
are retained separately and reapplied, then repository, kind, revision and instance
type are validated. The exact Git source must already be available in the configured
checkout so the CLI can read the pinned deployment definition and health checks;
it never evaluates the current branch as a substitute.

When neither image copy exists, the CLI reports the required fingerprint and Git
revision. Recover the original artifact, or rebuild that exact source and import
it. Reproducibility and upstream availability are not guaranteed. Only the original
fingerprint is accepted. A different build of the same revision is insufficient.
The CLI does not silently rebuild, download arbitrary images or use a newer root.

After confirmation, an existing service first receives a fresh verified backup
through its host-local systemd unit. The lifecycle lock checks that backup against
the current UUID and volumes. The worker rechecks the approved configuration,
profile, pools, volumes and image before mutation. For Borg recovery it verifies
the archive and checks volume markers before switching devices. It mounts
fresh, empty ZFS volumes under a private extraction directory and streams
Borg data directly into them. Each extraction rechecks repository and archive
IDs under Borg's lock. The worker validates markers again and unmounts the
volumes before starting the guest. Allow space for the destination volumes,
preserved old data, image import and metadata. No second persistence-sized
copy is staged in `/var/tmp`. The old service remains stopped during the
payload transfer. Allow for both the preflight read and the extraction in
the recovery time estimate. Local same-pool recovery uses ZFS clones.

On failure inspect the lifecycle marker, `findmnt` and the restore record
before reconciliation. A failed extraction may leave fresh volumes mounted.
Never recursively remove the staging directory while it contains mounts.

The old service is gracefully stopped and retained with `boot.autostart=false`
and every NIC masked by a `none` device. Its protected volumes are renamed `RETAINED_INSTANCE-persist` /
`RETAINED_INSTANCE-data` and reattached;
unattached protected volumes with the original canonical names are also retained. Fresh
canonical volumes and an instance from the selected image receive the restored
data. Container volume idmaps are passed to Incus for UID/GID and ACL translation
on first start. VMs require explicit VirtioFS and the exact host mmap opt-in.
All copying occurs while the destination guest is stopped. The pinned health
checks must pass before the operation completes, followed by an automatic fresh
backup through the normal host unit.

An unbacked `/data` volume stays on its original pool under its canonical
name. Restore checks exclusive ownership and pins its ZFS GUID before
reattaching it to the recovered service. If that volume is lost, Borg cannot
recover it. A complete local shutdown set includes both disks and supports
paired rollback. If that set is unavailable, inspect the separate safety
backup and its earlier capture time before proceeding.

Retained instances carry `user.service.restore-retained`. Backup discovery reports
them separately and excludes them only while they are stopped, non-ephemeral,
not configured to autostart and have no network device. A broken fence fails
backup discovery. Do not start a retained instance or remove its fence without
reviewing its volume markers and identity. Retained volumes, images and roots are
never automatically deleted. Review and remove them only after accepting the
recovery and its data-loss window. A failed post-restore backup reports that the
restore itself completed; it does not undo it.

A failure leaves the ordinary durable lifecycle marker plus a credential-free
`/var/lib/incus-backup/restores/restore-RETAINED_NAME.json` record. Failed copies
may leave their destination dataset mounted for inspection; never start that
guest before reconciling the mount and partial contents. Inspect all affected
resources, then explicitly resolve the lifecycle operation ID. Never retry blindly
or automatically replace post-restore writes.

Automatic restore currently requires one declared managed-network profile,
canonical persistence devices, a pinned deployment definition and complete recovery
metadata with structured configuration.
Containers and VirtioFS VMs use the same storage/recovery flow. External mounts,
unsupported devices, changed network profiles and missing ownership mappings fail
closed and need the reviewed manual procedure below. `create` and `upgrade` remain
container-only; VM support here is limited to recovery of an existing declaration.

## Manual recovery

Reconstruct the host from Git when needed. Schema 2 service data archives contain
persistence and structured recovery metadata, and reference a separate verified
image archive. Recover repository access, passphrase/key material and
the declarative source revision from their independent recovery locations. Do not
place real production credentials or identities in a test project.

1. Select one complete recovery point for the service and run a full Borg data
   check. Inspect `manifest.json`, configured/expanded instance configuration
   and volume metadata. Confirm the service, instance type, source revision,
   root image, snapshot set, database compatibility and excluded dependencies.
   Record the data-loss window relative to the latest production writes.
2. Fence the original service and its Tailscale identity before restoring that
   identity. An isolated test restore must use a separate test identity or
   remain disconnected. Acquire the backup lifecycle lock for the reviewed
   restore script; reconcile any pending capture before changing attachments.
3. Provision a fresh instance from the matching pinned root and fresh,
   independent Incus ZFS filesystem volumes. `/persist` must be on `fast`;
   `/data` may be on `fast` or `bulk`, regardless of its original pool.
   Preserve canonical names and device paths. For VMs use explicit VirtioFS and
   the exclusive mmap opt-in in the service contract. Keep application startup
   fenced until restored volume markers and mounts pass validation.
4. Extract as root into a private staging directory using Borg 1
   `borg extract --sparse REPOSITORY::ARCHIVE`. Use a trusted archive and check
   its path allowlist. Preserve numeric ownership, modes, ACLs, xattrs, hard
   links, symlinks and timestamps. Do not follow symlinks into `/data`.
5. With the destination guest **stopped**, resolve its actual datasets through
   Incus pool configuration and ZFS. Incus volumes use legacy mountpoints: a
   host-side restore may require `mount -t zfs DATASET MOUNTPOINT`. Copy each
   matching `volumes/ROLE/` tree with metadata preserved, then unmount before
   starting the guest. Never copy into the live path of a running VirtioFS VM.
   Reconstruct container UID/GID mappings from the archive metadata and the
   new instance's actual map; do not assume two hosts use the same offsets.
   Stop and resolve mismatches before starting the application.
6. Validate the mount guard, database integrity and expected records, ownership,
   ACLs/xattrs, persistent identity, application health, tailnet-only ingress,
   and external dependencies. The archive preserves external references but
   not their contents. Missing external dependencies need their own recovery.
7. Cut over only after verification and operator acceptance. Preserve the
   original volumes until the recovery and data-loss decision is accepted.
   Resolve a failed lifecycle marker only after inspection; never automatically
   roll back post-upgrade writes. Obtain a verified backup after cutover.

`tests/hostlab-full-restore.sh` is the executable synthetic recovery example.
It destroys the original guest and volumes, restores into fresh volumes, moves
secondary storage from `bulk` to `fast`, and checks database and filesystem
semantics. Its hardcoded synthetic repository, credentials, and fixture names
are test infrastructure. `tests/service-restore-live.py` exercises the production
CLI on a disposable synthetic host.
