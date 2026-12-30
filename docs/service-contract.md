# Adding and maintaining services

[AGENTS.md](../AGENTS.md) is the normative contract. Use
[deployment](deployment.md) for artifact import and rotation,
[backup](backup.md) for host configuration and [restore](restore.md) for recovery.

## Guest definition

Place each service in `guests/<name>/default.nix`; keep package expressions beside
it when they are pure Nix. Shared Rust tools belong in `packages/`. Register one
configuration and its image/metadata outputs in the flake. Rehearse that same
artifact with separate test volumes and credentials. For reusable images, enable
`incusGuestPersistence.identityFromIncus`, leave project/name and enrollment
project/service null, and set `user.service.project` on each Incus instance.
The runtime reads the Incus metadata hostname and explicitly accepts only `prod`
or `test`; the operator must match that declaration to the actual project.
Static reference fixtures can still declare their identity in Nix.
Expose `<service>-container-image` and `<service>-container-metadata` in the
flake. Main CI discovers production guests from the versioned releases and
calls `prepare-guest.yml` and then `build-guest.yml` for each bump. See [release distribution](deployment.md#build-import-and-create).

Import `modules/nixos/guest-persistence.nix`, declare the project, name, instance
type and all services needing persistence in `guardedServices`. Import
`modules/nixos/service-tailscale.nix`, declare its tag/state path/Serve routes,
and declare additional credentials through `serviceEnrollment`. The shared
module is used on the host too; `guest-state` remains guest-only.
The reference container and VM under `examples/` show the minimum composition;
T3 demonstrates impermanence mappings and packaged skills.

## Persistence

| Resource | Required convention |
| --- | --- |
| Production instance | `prod/<name>`, non-ephemeral, replaceable root |
| Primary custom volume | `<name>-persist` on `fast` (default) or `bulk`, backed-up filesystem, mounted at `/persist` |
| Optional secondary | `fast` or `bulk`, `<name>-data` under either backup policy, mounted at `/data` |
| Marker in each volume | `.incus-service-volume`: `PROJECT:NAME:ROLE:NAME-ROLE` |
| External data | Read-only by default, independently managed and excluded from service backups |

Volumes are exclusive and independent of production instance deletion. No block
or ZFS block-mode persistence. `lib.mkServiceDevices` generates canonical devices;
it does not create or inspect them. A test may use `dependent=true` for disposable
storage, but persistence/rebuild tests need non-ephemeral guests and independent
volumes. Stopping an ephemeral instance deletes it.

The mount guard checks the actual mount, marker and VM filesystem type. The marker
catches accidental attachment errors; it is not authentication. Host lifecycle
preflight must also verify expanded devices, source volumes, pools and exclusivity.
Preserve numeric service UIDs/GIDs. Map only authoritative state; keep caches,
packaged skills and release configuration on the replaceable root. Do not persist
an entire home to preserve a few application directories.

Mount external filesystems read-only by default. The [media contract](media-storage.md)
limits the writable bulk library disk to its single owner. Managers see
category-specific network mounts inside their own guests. Keep other
application writes on the two owned volumes or disposable storage. Document
the external data source, its independent backup and how to restore access.
The guest backup excludes external mounts even when the application needs
them at startup. The managed deployment path rejects unrecognized devices.
Do not add a writable external disk to work around quotas or use an external
mount as a communication channel during an offline trial.

### Service-facing data path

Applications use `/persist` for private state and `/data` for optional data.
Omitting `volumes` provisions a 4 GiB `/persist` on `fast`. Both roles
default to `fast` with backup enabled. Set `volumes.persist.pool = "bulk";`
to move the primary disk while keeping its default quota. Only `data`
may disable backup and it always requires a size.

- `volumes.data = { pool = "fast"; size = "100GiB"; backup = true; };`
  provisions an exclusive filesystem named `<instance>-data` on fast or bulk.
  The guest validates both markers. Both disks participate in Borg, the
  shutdown snapshot and paired rollback. The internal Borg stream retains
  its `volumes/persist-data` key so existing recovery points remain readable.
- `volumes.data = { pool = "bulk"; size = "4TiB"; backup = false; };`
  uses the same provisioning and quota checks. The guest guards both disks.
  Keep one complete shutdown snapshot set until a later upgrade passes
  health checks and post-upgrade backup. Borg excludes this volume and service
  removal retains it. Restore requires the existing filesystem and preserves
  those bytes.
- Network views such as Radarr and Sonarr SSHFS are guest mounts. They
  grant no Incus disk access and never enter the client backup.

#### Upgrading existing data volumes

Install the matching host tools first. Review `deploy upgrade NAME --plan`
for Immich, Nextcloud and Paperless individually. The 4.0.0 change requires
manual approval. The host accepts previous revisions and their archives.
After a verified backup and shutdown snapshots it renames the secondary
filesystem and changes the device while fenced. The guest rewrites only its
own exact legacy marker. Nextcloud updates storage paths in PostgreSQL,
preserving numeric IDs. A collision aborts the transaction.

On isolated health failure the host reverses the rename before restoring
the shutdown pair. A partial rename or a GUID mismatch leaves the guest
fenced. Inspect both names, the lifecycle journal and snapshots before
recovery. Never initialize a populated volume or clear the journal to retry.
After network release, preserve new writes. Recover an older layout only
with its matching root and backups on an empty destination. Verify the new
post-upgrade point before allowing normal retention to expire older backups.

## Credential enrollment

Hosts and guests bundle the shared Rust `enroll-service` command through
`services.serviceEnrollment`. Declare provider kind, executable, persistent state
directory, UID/GID, home and non-secret scope settings. For guests, the declaration
must match the guarded service identity. Hosts declare `instanceType = "host"`, a hostname,
and a `/persist` filesystem with `neededForBoot`; the CLI validates its real mount
source instead of a guest marker. Every state directory must be on `/persist`,
either directly or beneath a persisted bind mount. Use `user` for an existing
account with dynamically allocated IDs, or explicit `uid`/`gid` for service users.
`gitCredentialHelper` configures HTTPS Git to use the current system's `gh`;
its state directory must be `HOME/.config/gh`. Host Tailscale declarations explicitly
preserve SSH, DNS and netfilter policy; guest defaults keep SSH disabled.
Never include credentials in Nix, images, arguments or logs.

For runtime identity, `guest-state prepare` validates mounts and markers and
sets the hostname before startup. `identity` displays the resolved name/project;
the shared Tailscale module activates an enrolled identity using that name and the
declared tag. `prepare --initialize` creates markers only on correctly mounted guest volumes containing
no files or links; empty bootstrap directories are allowed.
The guest API supplies only local metadata; it requires no host management
credential and is hidden from the T3 service namespace.

The operator invokes `enroll-service list`, `status`, or `enroll NAME` locally
on the host or through a host-local guest console. Enrollment requires a terminal
and runs the provider's native login as the declared account. It validates the volume, directory owner
and privacy before login, then checks provider status. Existing valid credentials
are retained. Client-managed state persists; the CLI and declaration rotate with
the root. The CLI has no daemon, listener or privilege grant for agents.

Service-specific providers declare a unique name and a store executable
under `services.serviceEnrollment.providers`. The CLI verifies root and
the persistence mount before invoking `status` or interactive `enroll`.
The provider owns validation, private state and rotation. Required
providers gate aggregate status. Optional integrations remain explicitly
queryable. Kafka requires `broker` after Tailscale. T3 and publisher hosts
offer optional `kafka` enrollment directly over the tailnet. Repeating
the explicit shell enrollment rotates a client credential. Keep application
protocols and credential transfer out of the guest deployment gateway.

Built-in providers include Tailscale, Codex, GitHub CLI and Incus. The Incus
certificate must be restricted by the server to `test`; selecting a default
project is insufficient. Verification requires access to `test` and explicit
denial of `prod` and `default`. Revocation and server-side permissions remain
operator tasks. Add providers only when needed, with disposable login and root
rotation coverage. Static secret files may use systemd credentials where supported.
The host's Borg provider generates a persistent passphrase and an append-only SSH
key. `backup-guests recovery-export` lets the operator copy the passphrase and
Borg key export to 1Password in a private terminal after repository creation.
Full-access recovery/maintenance credentials stay separate. SSH keys
can be reissued through the provider account. This is a local handoff, not
automatic escrow or proof of recovery.
The backup repository and pinned server host key are configured separately.

## Deployment definition

For `deploy-guest`, add a standalone, data-only `guests/<kind>/deployment.nix`
using T3's schema. The CLI reads it from the imported image's exact Git revision
and evaluates it in restricted mode. Declare sizing, profile, nesting and health
checks as argv arrays. Declare `volumes.persist = { pool = "fast"; size = "32GiB"; };`
to override the default size. Optionally declare `volumes.data` as above. Arbitrary mounts and changes to the set of roles fail closed. Keep
lifecycle behavior in the shared Rust package. Every protected volume belongs
to the same pre-upgrade snapshot set and off-host backup.

Schema 2 requires a `backup` declaration. Declare `mode = "scheduled"` with
distinct `windows` drawn from `night`, `morning`, `afternoon` and `evening`,
or `mode = "manual"` with an empty list. Set a nonempty Borg retention policy
using `last`, `within`, `daily`, `weekly`, `monthly` or `yearly`. Manual mode
preserves mandatory lifecycle backups. All instances at one pinned revision
share the policy. The [per-instance pilot](backup-instances.md) uses it for
scheduling and retention. Install the schema 2 host tools before deploying
the new declarations.

Enable `services.serviceDeployment` on the host with repository, checkout and
unprivileged fetch account. Every CLI mutation runs synchronously through the
existing backup lock. Production rotation requires a fresh verified recovery
point. The automatic path reuses the scheduled capture under that lock and
rechecks its binding to the guest and volumes before changing the root.
Git defines the desired service. Incus records the deployed resources and image.
Backups escrow the exact immutable build image separately in encrypted Borg
storage; referenced images survive service-data retention. Stopped, network-fenced
roots retained during restore are recovery artifacts and are reported separately
from service discovery.
No independent deployment inventory is written. Recovery journals and archive
metadata serve different purposes and remain required.

## Offline upgrades and recovery

The installed release controls [automatic upgrades](deploy-console.md#scheduled-guest-upgrades).
Require manual approval by omitting `upgrade`. To opt in, declare scheduled
backups and `upgrade = { mode = "automatic"; allow = "minor"; };` or use
`"patch"` to stay on one minor version. Major releases require review.
Every intermediate step must have a verified release and a compatible
contract for automatic upgrades. A changed contract defers the upgrade
for operator approval. Manual review can approve CPU and memory limits,
root growth and in-place filesystem quota changes on the first step.
A manual plan can also move either volume between pools. Adding or removing
a role or changing backup coverage requires a separate migration.
Split later limit changes into separate reviews. Both manual and scheduled
production upgrades use the same in-place procedure. Explicit
operator restores still use fresh volumes to preserve newer user writes.

1. After the verified backup, the guest can accept further writes. Gracefully
   stop it, disable autostart, mask the NIC and verify isolation.
2. Recheck approved quotas, journal and verify any in-place quota changes,
   then take a no-expiry shutdown snapshot of every owned volume. This
   includes committed writes since the backup. Record filesystem
   and snapshot GUIDs with the shutdown point. Each snapshot must be the
   newest on its filesystem. Keep automatic removal of newer snapshots
   disabled at both pool and volume level.
3. While stopped and fenced, recheck project quota, journal each approved
   limit change and verify the effective value. Rebuild the pinned root and
   boot it on the same volumes while fenced. Paired rollback restores the
   original CPU and memory limits before boot. Storage resizes stay in effect. Unexpected limits or failed restoration
   leave the guest fenced for operator review.
   The offline health contract is mandatory. Success keeps the migrated
   data. Stop, recheck and record network release before restoring the NIC.
4. On a failed isolated trial, stop the candidate. Validate the entire set
   before each Incus volume snapshot restore, including root provenance,
   exclusive ownership and absence of newer snapshots. Restore in place,
   check each head with ZFS diff, then rebuild the previous root. Verify
   the old application offline before restoring networking. This discards
   private migration writes. Do not rely on them for diagnostics.
5. An interruption between restores can leave a mixed set. The lifecycle
   journal, disabled autostart, network fence and `user.service.restoring`
   mark incomplete recovery. Do not start the guest or clear the incident
   until the complete pair is reconciled. Even a completed rollback requires
   operator review. The failed fingerprint blocks automatic retries.

Once network access may have returned, assume clients can have written
data. The isolated rollback path ends at that boundary. A later failure
requires inspection and an explicit [paired restore](restore.md) decision.
Check application access from the tailnet separately after promotion.

### Safety argument across generations

Treat a generation as one image and its entire volume set. Assume exclusive
lifecycle control, durable application commits to owned volumes, intact ZFS
storage, and no external write channel outside the validated devices.
The invariant is that only the selected generation can accept external
writes, and automatic recovery never switches away from a generation that
may have accepted new writes since the shutdown point.

- **Base case.** Only the original instance serves clients. A routine
  backup briefly stops it and then resumes the same volumes. Upload failure
  cannot revert the head. The next shutdown captures any later commits.
- **Inductive step.** The isolated candidate starts from that shutdown
  state. With networking absent, candidate writes are private. Failure can
  restore the exact shutdown set, then verify the old root and health.
  Success keeps the tested state. Both paths stop and recheck the chosen
  pair before recording network release. From that moment only this pair
  may serve and no automatic fallback is allowed. The invariant therefore
  holds for the next step, including intermediate releases.
- **Interruption.** Unexpected state halts unattended progress. A durable
  lifecycle incident requires inspection. A pending backup is retried from
  its journal. Neither is permission to discard a possibly live head.
- **Reclamation.** Match service, role and recorded snapshot identity. A newer timestamp
  alone proves nothing about ancestry or a sibling branch. Release only
  the explicitly eligible leaves described below. Missing identity proof,
  a hold or a dependency prevents automatic reclamation. Deletion of two
  volumes is sequential, so interrupted cleanup can require reconciliation.

This argument covers rollback-induced loss. It cannot prove application
migration correctness, suppress private background work, or protect writes
made since the latest verified Borg point against loss of the entire host.
A healthy offline boot does not prove subsequent tailnet reachability.

### Shutdown snapshot retention

Retain the newest shutdown pair for explicit recovery. After a later upgrade
creates a verified off-host point, retire older recorded shutdown sets of
the same instance only if their filesystem and snapshot GUIDs still match
and no holds or dependencies protect them. Never reclaim a moved dataset,
unrecorded snapshot or explicit restore volume by name alone. Ordinary
backups retire only superseded routine captures. Borg retention is separate.

An upgrade needs physical space for the changed blocks and room under each
filesystem quota. It creates no additional custom volume. Review the
[capacity checks](incus.md#resource-budgets) before a large migration.

## Runtime and acceptance

Use a dedicated unprivileged account, explicit writable paths and guarded startup.
Bind application ingress to Tailscale or loopback behind Serve; block direct
bridge/LAN/public access. Persist the Tailscale identity. No Funnel or guest SSH.
Record what the application account can access: systemd restrictions do not isolate
an agent from other processes and credentials using the same account.

Before deployment, rehearse the actual built root with synthetic state and separate
test identities. Verify application health, authentication/revocation, persistence
across root rotation, changed/removed packaged skills, backup exclusions and a
restore into new volumes. Verify database migration and rollback compatibility for
each release. The [test guide](../tests/README.md) lists shared regression coverage.

### Offline readiness and CI

The release must start with only loopback and the Incus guest channel.
Skip Tailscale activation and Serve without a NIC. Workers must tolerate
offline execution and preserve pending external operations. Local initialization, database migrations and the
application must work without DNS, an upstream API, downloads or a vault
login. Include the required assets in the image or owned storage. Test local
readiness through the mounted volume markers, service units, local sockets
or loopback endpoints. Never treat missing connectivity as permission to
skip a required application or storage check.

The per-guest `-offline` CI checks exercise the built images on PRs.
Before attesting and publishing each production guest, the
[preparation workflow](../.github/workflows/prepare-guest.yml) starts a
[disposable Incus host](../tests/guest-offline.nix) with ZFS. It checks
the release checksums and passes the actual `metadata.tar.xz` and
`rootfs.tar.xz` pair to the [offline image check](../tests/guest-offline.sh).
The check boots that fingerprint in the test project, initializes synthetic volumes,
restarts, and checks `guest-health --json`, persistence and inactive
Tailscale units. Kafka uses a disposable loopback SCRAM credential to
exercise the initialized broker. Add each new service's volume layout,
required instance settings and synthetic setup to this check. Keep all
production credentials, data and network identities out of the lab.

The [automatic upgrade acceptance test](backup-testing.md#automatic-guest-upgrade-acceptance)
also exercises rollback with writes after the scheduled capture. Run
`automatic-failure` before `automatic` on fresh disposable fixtures. Confirm
that both the container and the VirtioFS VM recover the original volumes,
and that private migration writes disappear while late client writes survive.

## VM persistence

VM devices explicitly use `io.bus=virtiofs`. Workloads requiring shared mmap need
an exclusive-device host declaration, followed by workload validation:

```nix
services.incusExclusiveVirtiofs.services = [
  { project = "prod"; instance = "example"; devices = [ "persist" ]; }
];
```

The wrapper adds `--allow-mmap` only for listed canonical devices. Do not use
unsafe caching, share the volume, or access its live host path while the VM runs.
Backups read immutable snapshots; restores require a stopped owner. Validate WAL,
locking, mmap/flush, fsync, permissions, ACLs/xattrs and workload performance.
Containers do not need this host opt-in.
