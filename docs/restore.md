# Restore a service

Reconstruct the host from Git when needed. Service archives contain persistence
and recovery metadata, not the host or guest root. Recover repository access,
passphrase/key material, the pinned old root image and its declarative source
revision from their independent recovery locations. Do not place real
production credentials or identities in a test project.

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
   `/persist-data` may be on `fast` or `bulk`, regardless of its original pool.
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
are test infrastructure, not a production restore CLI.
