# Service backups

See [per-instance backups](backup-instances.md) for the signed pilot, its
security gate, interactive enrollment, incremental verification and monthly
maintenance. Use the [release checklist](backup-rollout.md) to rehearse the
switch, check coverage and roll back. See [signed maintenance](backup-maintenance.md)
for holds, approvals, credential rotation and physical reclaim.
The [original rollout plan](backup-implementation-plan.md)
records the design. The [backup-admin and lifecycle plan](backup-admin-plan.md)
describes the proposed workflow and production rollout. See also the
[workstation diagnostics](backup-admin.md). Activating this host release
disables the old timers. The new timers remain off during supervised enrollment.

`backup-guests` is a host-local Rust runner packaged by Nix. It backs up each
eligible `prod` service's exclusive `/persist` filesystem volume and optional
protected `/data` filesystem volume, plus recovery metadata. Legacy roots retain
coverage of `/persist-data`. It excludes instance roots, host state, independent
unbacked data, network mounts, unattached volumes, and every
non-production project. Agents use only the outer `test` project; the unattended
runner uses the host's local Incus socket and ZFS tools.

## Previous shared schedule

On the shared release at `607096a`, in the host timezone
(`Europe/Zurich`), capture runs daily at 02:00
and full repository verification runs on Sunday at 03:00. The host enables
weekly pruning on Sunday at 05:00 (`services.incusBackup.maintenance.enable`).
Persistent timers catch up missed runs. When queued together, systemd orders
capture before verification and both before pruning. Each scheduled command
uses `--wait` for the shared host backup and lifecycle lock, so a long run
delays the next job. Manual commands fail on contention by default.
Pruning still checks for pending operations and performs its own full data
check. Monitor failures and the age of each service's latest verified point. Use the
[backup lab](backup-testing.md) for disposable Incus, ZFS and Borg tests.

## Previous shared credential enrollment

Systemd loads credential files at execution; secrets never enter the Nix store.
On the host, `sudo enroll-service enroll borg` first asks whether the repository
is new or existing. For a new repository it generates a 48-byte random
passphrase; for an existing repository it accepts the current passphrase
without terminal echo. It generates an Ed25519 SSH keypair in the persistent,
root-only `/var/lib/incus-backup-credentials` directory and prints the public
key. Add that key in BorgBase, create or select the repository, and assign the
key append-only access. Type `ready`, then paste the repository URL from
BorgBase. The command scans the SSH host key and requires you to type the
matching fingerprint shown in BorgBase before pinning it. It then initializes
new encrypted Borg 1 storage or validates an existing repository; no further
input is needed. Enrollment finishes only after repository access, encryption
mode and key export pass validation. If interrupted, rerun the command; it
reuses existing credentials and does not replace an initialized repository.
The repository URL is stored locally and loaded by the backup unit as a
systemd credential, without entering Git or the Nix store.

Later, use `sudo backup-guests recovery-export` in a private terminal. It queries
the enrolled repository and displays its URL, ID, encryption mode, Borg version,
encrypted key export and passphrase. Save that repository recovery record in
1Password. The SSH key is replaceable through the BorgBase account, and the
provider's published SSH host key can be verified and pinned again on a new host.
Retain independent access to the BorgBase account and verify the 1Password copy
by a separate restore rehearsal.
The CLI does not contact or write to 1Password and cannot attest that a copy was
saved. Do not run the recovery display in a recorded terminal session.

Keep full-access recovery access outside the host and configure BorgBase's
Compaction tab for scheduled cleanup after reviewing the retention schedule.
`enroll-service status` checks the locally completed enrollment; `enroll borg`
and `backup-guests recovery-export` also verify remote access. The recovery display refuses an
unavailable repository, unknown encryption mode, or missing key export.
The current host recovery workflow supports Borg 1 `repokey` and
`repokey-blake2`. A `keyfile` repository needs a separate persistent Borg key
file and explicit key-location configuration before it can be used here.
SSH requires a pinned host key, noninteractive public-key authentication, and
bounded connection/keepalive timeouts. Backup and verification use the
append-only key. Scheduled pruning uses that same key. Backup runs require an enrolled encrypted Borg 1 repository.

Borg security state and journals live under persistent `/var/lib/incus-backup`;
rebuildable cache data lives under `/var/cache/incus-backup`. The systemd units
set `BORG_HOST_ID=%H@%m` so changes in network interfaces or command PATH do not
prevent recognition of stale local locks. Machine identity persists across
host root rollback. Never clone that identity to a concurrently active host.
See [Borg environment variables](https://borgbackup.readthedocs.io/en/1.4.4/usage/general.html).

## Capture, upload and cleanup

Capture and retention are production-only. The only command taking an
explicit project is [`backup-guests restore`](restore.md). It can restore a
local ZFS point in its original project. Borg restore is restricted to `prod`
and requires separate credentials. `run [NAME]`, `history [NAME]`,
`prune [NAME]`, `remove NAME` and `abandon-capture NAME POINT` target production.
Explicitly supplied repository credentials override the configured host append-only
credentials for repository operations; `compact` always requires explicit credentials.

`backup-guests run [NAME]` shows a compact confirmation table with
service state, volume mappings, contract violations and pending captures.
Pool resources are included in the JSON plan.
`--plan` prints read-only JSON without loading Borg credentials or capturing data;
contract violations produce a failing exit status. `--yes` approves unattended
execution. Noninteractive execution without either flag is refused. Discovery and
source identity are rechecked under the shared lock after approval; capacity is
checked again before capture. Discovery validates canonical names, ZFS filesystem
volumes, exclusive independent attachments, allowed pools and explicit VirtioFS
without unsafe caching. Invalid services remain untouched; independent valid
services may complete, with a failing overall result.

The credential-bearing `backup-guests-service@NAME.service` template calls
`run NAME --yes` for targeted deployment backups. Per-instance rotations
use a [separate capture unit](backup-instances.md#opt-in-root-rotation)
with full readback by default. The shared scheduled unit calls
`run --yes` for all production services. Interactive operators can invoke the
binary directly without choosing a systemd unit or supplying backup credentials.

Each data archive and its referenced image archive form a complete recovery set
for one service. Scheduled runs capture one guest at a time. Once a running
guest has resumed, its upload can overlap capture of the next service.
The handoff has no queue, so the producer can get at most one capture ahead
of the uploader. A targeted run adds a new archive for that service and leaves
other services' archives unchanged. Restore each service from its
chosen archive. Applications needing consistency across multiple services require
additional coordination; the shared repository alone does not provide it.

`backup-guests run` first checks encrypted repository access. Before each new
capture it requires at least 10% free pool capacity and `minimumFreeBytes`
(default 256 MiB). It durably records the instance UUID, original state and
intended snapshot set, gracefully stops a running instance, verifies it is
stopped, and snapshots every owned volume before restarting it. Intentionally
stopped instances stay stopped. No forced shutdown is used.

The Rust client talks directly to the local Incus Unix socket for discovery,
guest state changes, snapshots and recovery metadata. It waits for the exact
asynchronous operation to complete. Image export still uses the Incus CLI to
handle split artifacts. The two YAML views use JSON syntax, valid in YAML 1.2,
and come from the same instance response as the structured restore input.

Upload reads read-only ZFS snapshot mounts at stable per-service staging paths
under `/run/incus-backup`, never live persistence directories. Replay also
cleans matching stale mounts left by process death after archive commit.
One archive contains both volumes from one quiesced point:

```
manifest.json
config/instance.yaml
config/instance.json       # structured restore input
config/expanded.yaml
config/volumes.json
volumes/persist/
volumes/persist-data/       # stable archive key for backed-up /data or legacy /persist-data
```

Archive names are `HOST--prod--SERVICE--backup-guests-UNIXNANOSECONDS-PID`.
The manifest records logical paths, source pools and datasets, snapshot GUIDs,
original state and clean-shutdown consistency. Schema 2 manifests require the
UTC capture time as Unix seconds, `user.service.revision` when available,
`volatile.base_image`, image properties, ownership/idmap settings, device
mappings, volume properties and excluded dependency references. Retain declarative
source revisions independently. Restore selectively applies reviewed
declarative settings and volume ownership metadata; it never blindly replays volatile instance identity.

The runner checks the committed paths and manifest, live identity, volume
attachments, ZFS datasets and snapshot GUIDs. An upload failure leaves the
complete capture in the journal. The next run retries that point and skips a
fresh capture for that service, including when Borg already committed it.

In [per-instance mode](backup-instances.md#rolling-local-recovery) the latest
completed capture stays on ZFS. The shared repository workflow deletes its
temporary snapshots after verification. Both keep completed journals for
audit. Separate `pre-upgrade-*` and `pre-rollback-*` lifecycle snapshots follow
the retention rules below.

## Retained root images

Before committing each new service data archive, the runner ensures the exact
`volatile.base_image` is retained in the same encrypted Borg repository as
`incus-image--sha256-FINGERPRINT`. This is an export of the immutable build image,
not a snapshot or backup of the running root. Data archives continue to contain
only owned persistence and recovery metadata. The manifest's
`recovery_metadata.image_archive` references the separate image archive.

The image archive contains `image.json`, the exported metadata/unified tarball,
and an optional split root filesystem. The runner hashes the exported byte stream
in Incus order and requires the original fingerprint. Borg data verification and
file-set validation must succeed before the data capture can advance to archived
or cleaned. An existing image archive is verified and reused, so many services and
recovery points can reference one image. The service has already resumed before
image export/upload; private export staging is on disk under `/var/tmp`, rather
than in the memory-backed runtime directory. A missing exact local image blocks
completion if no verified image archive already exists.

Within a single packaged `run`, services sharing an image can reuse its successful
readback. The repository ID, image archive name and Borg archive ID must match.
The runner checks that binding again alongside the committed data archive before
advancing the journal. No verification result survives the command. Every data
archive still receives a full readback.

Per-service pruning never selects the image namespace. Image archives are retained
conservatively even after their last data reference expires; there is no automatic
image garbage collection. Do not delete an image archive while any retained data
archive references it. Interrupted image uploads can be retried without publishing
a successful data recovery point; a committed image without a data reference is
safe to keep.

`backup-guests history [NAME]` discovers production services and historical recovery points
from Borg without requiring a surviving instance. The default table shows
one row per point, newest first, with UTC time, service, type, short revision,
image fingerprint prefix and check result. CT means container and VM means
virtual machine. Use `history --latest` for one row per service identity or
`history NAME --details` for full identifiers. Metadata checks do not read
all volume contents. See the interactive
[restore command](restore.md).

`history` checks manifest structure and image-record identity, and reports missing
or invalid references. It includes removed services and source hosts; `NAME` is an
exact service-name filter across those hosts. `--json` emits the shared Borg
recovery catalog used by `backup-guests restore`. `--verify` additionally checks
each selected data archive's allowed file layout and encrypted data, and each
referenced image's encrypted data. Shared images are verified once per invocation.
Failures identify the affected points and return a nonzero exit status; ordinary
listing explicitly says that data has not been verified. This does not replace a
whole-repository `verify`, which also covers archives outside the selected history.
Local ZFS points are included in `backup-guests restore prod --list`.

The Nix package uses the pinned Borg 1 Python API to read multiple archives
under one repository lock. A named history query skips unrelated archive names,
then checks the exact service and project in each candidate's authenticated
manifest. Use unscoped history to inspect all services. Approval prompts and
writes end the read phase. Subsequent checks open a fresh repository view.
Multi-command operations can reuse the configured OpenSSH connection through a
private, per-client socket. No shared SSH agent or persistent catalog is needed.
The Rust runner starts a command-scoped worker for multi-step operations using
the configured SSH transport. The worker imports Borg once. Each request runs
in a fresh child with its own repository, cache state and adapter hooks. The
parent never opens a repository. Append-only and full-access commands have
independent workers and sockets. On command exit, including errors, the
worker asks OpenSSH to terminate its private masters and Rust waits for the
worker. A ten-second idle timeout provides a fallback if the worker itself
is killed. Private recovery export runs separately.

When no journal needs replay, the runner starts the first capture after
validating the repository inventory. It uses that same read phase to verify
the first planned image while Incus captures and resumes the guest. Only
the staged manifest determines which image the backup actually references.
Before creating a service archive, the packaged writer checks the repository
and image archive IDs under Borg's exclusive lock. A changed image aborts
creation. An already committed archive still requires independent readback.
Writes remain serialized and the journal advances only after readback checks
the image identity again and verifies the service archive.

The reader sends the inventory to Rust in groups of 256 entries. Rust keeps
the complete validated inventory for the read phase, including for approval
comparisons. History, removal and retention read manifest metadata in groups
of up to 128. Ordinary history also batches distinct retained image headers,
item lists and metadata chunks, then checks each image's full layout.
An in-memory cache holds up to 16 MiB of encrypted metadata under one Borg
read lock. Borg authenticates and decodes the chunks, including cache hits.
The cache ends with the read phase.

For ordinary `history`, new service archives can skip downloading the file
list. The encrypted Borg archive comment contains a reference to the single
chunk holding the actual `manifest.json`. A keyed digest binds that reference
to the archive name and ordered item stream. The reader checks the binding
against the current archive header and fetches the chunk through Borg.
There is no second copy of the manifest or separate catalog to refresh.
Existing archives, multi-chunk manifests and copied comments with stale
bindings use the file list. No migration is required.

Post-upload readback checks the reference against the archived file.
`history --verify`, recovery, removal and retention still traverse the
archive items. Data verification checks contents, layouts and retained images.
Repository verification checks encryption and repository identity under the
same lock as Borg's full `check --verify-data`. Recovery export reads the
repository ID and encrypted key together and checks the ID in the key header.

## Interruption and lifecycle recovery

An interrupted run can leave more than one service with an unfinished
journal. Inspect each independently. The runner scans the durable journals
under the lifecycle lock, processes previous work first and excludes those
services from fresh capture for the rest of the run.

| Durable phase | Next action |
| --- | --- |
| `prepared`, `quiescing` | Ambiguous or partial capture; automatic replay refuses this service. Inspect state and snapshots. |
| `snapshotted` | Complete set; revalidate identity and resume only if originally running. |
| `resumed` | Retry upload of the same set; an already committed matching archive is verified and reused. |
| `archived` | Recheck the upload and finish local retention or shared-mode cleanup. |
| `cleaned` | Complete. Per-instance snapshots may still be retained. |
| `abandoning` | Retry the explicitly requested abandonment after checking identity. |
| `abandoned` | Rejected capture; snapshots remain for operator inspection. |

After inspecting an ambiguous capture, `backup-guests abandon-capture NAME POINT`
resumes an originally running service only after identity and attachment checks,
and marks that point abandoned. It never combines partial snapshots, deletes
those snapshots, or restores data. After that inspection, `prune` may remove the abandoned snapshots when no matching
Borg archive remains; native holds and clone dependencies are preserved. Corrupt journals
and changed identities require manual investigation.

Use `backup-guests with-lock -- /path/to/reviewed-upgrade-script` for root changes
and data migrations. This generic supervisor does not load backup credentials for
arbitrary child commands; reviewed Borg commands must receive an explicit Borg
environment. It rejects pending captures, durably records the lifecycle
operation, and passes its lock to the child. Successful exit clears the marker.
Failure, a missing executable, supervisor death, or host reboot leaves the marker
and blocks new captures and maintenance. Inspect the operation and service
state, then explicitly run `backup-guests resolve-lifecycle ID`, using the ID in
`/var/lib/incus-backup/journals/.lifecycle`. This acknowledges reconciliation;
it does not repair or roll back the service. `with-lock --require-backup NAME UNIX_NANOSECONDS -- COMMAND` additionally requires
a cleaned, verified capture newer than the supplied start time for the current
instance UUID and owned volumes. It passes the selected recovery point to the
child; an old successful unit result alone is insufficient. `deploy-guest` uses
this check automatically after its targeted backup completes. No additional
persistent deployment record is introduced.

The lock prevents resolution while
the child still holds it. Upgrade scripts must run synchronously and must not
invoke another backup command while holding the lock.

## Verification and retention

To explicitly forget a service's backup history, run on the host:

```sh
sudo backup-guests remove NAME
```

This is separate from `deploy-guest remove`, which preserves Borg history. The
backup command works whether the guest is live or removed, scopes selection to
the current host and `prod`, and shows every selected recovery archive and any
image archive no remaining managed recovery point references. References from
other services, hosts and projects protect shared images. An absent service
history or invalid/incomplete recovery metadata is refused before deletion.

The command asks one yes/no question; `--yes-data-loss` explicitly approves a
noninteractive deletion. It uses the configured append-only credentials unless
an explicit Borg repository environment is supplied. No guest is stopped or
deleted, and a live service will acquire new history on its next backup. Local
snapshot caches are reconciled by the next `prune`.

After confirmation, repository data is verified. The approved repository ID and
complete archive-ID inventory are rechecked under Borg's exclusive delete lock
before native multi-archive deletion, protecting against concurrent new image
references and archive replacement. The pinned Borg adapter adds only this
approval check; Borg owns deletion, transactions and append-only semantics.
The existing host lifecycle lock excludes capture and maintenance. Failures or
interruptions leave the approved inventory in the existing lifecycle journal;
inspect committed history and resolve its exact operation ID before retrying.

Logical deletion immediately removes archives from the catalog. It does not
compact, delete the repository or create separate deletion markers. Scheduled
server-side compaction, using separate full-access credentials, later reclaims
the deleted segments. Inspect unexpected deletions before compaction.

`backup-guests verify` runs Borg `check --verify-data` without repair. The weekly
verification unit does the same. `prune [NAME]` previews per-service retention
and local cleanup, asks yes/no, and then applies it. `--plan` only previews;
`--yes` approves unattended execution. The approved Borg inventory and native
retention decisions and local snapshot inventory are rechecked before mutation.
After the full data check, the packaged runner compares the repository ID and
all archive IDs, including checkpoints, under Borg's exclusive lock. It holds
that lock across the selected services. Borg commits each service separately,
so a failure can leave some series pruned. Local cleanup waits for a fresh
listing that agrees with Borg's retention decisions.
A named prune selects exactly that service on this host, including its retained
volume copies; other services remain untouched. Retention keeps 7 daily, 4 weekly,
and 3 monthly points per service according to
[Borg 1 retention semantics](https://borgbackup.readthedocs.io/en/stable/usage/prune.html).
It discovers historical services from repository manifests, so a
deleted service still has a retention series even after all its local volumes
are gone. `deploy-guest remove` preserves that off-host history; it removes protected
volumes and their identified snapshots. It retains unbacked `/data` for reuse
on restore. A pre-upgrade shutdown set includes all owned volumes and is
superseded only after a healthy upgrade and verified post-upgrade backup.
It can hold deleted blocks against the volume quota until then.
Exact archive-prefix membership
is checked before mutation, and other hosts/projects are excluded. Invalid or
ambiguous manifests fail closed. Mutation requires no pending captures or
lifecycle operation and a full data check. The maintenance unit runs `prune --yes`
with the append-only backup key. After Borg commits retention, it lists the
remaining archives and reconciles managed local service snapshots against that
exact host/service/recovery-point set. Lifecycle snapshot descriptions bind them
to their verified Borg backup; capture journals identify abandoned or completed
capture snapshots. This includes copies on unattached retained volumes, without
adding those volumes to backup capture. Unknown or malformed managed metadata
fails closed before pruning; unrelated manual/root/test snapshots are excluded.

`prune --plan` uses Borg's own retention decisions to preview both stores.
Actual cleanup verifies native snapshot GUIDs and deletes through Incus without
force. ZFS holds, clone dependencies and deferred destruction are reported and
preserved; remove reviewed dependent resources before a later prune. Retained
volume heads and local root images are not deleted. The shared lock protects the
whole operation; interruption/failure leaves the existing lifecycle marker until
its exact ID is inspected and resolved. Configure scheduled server-side compaction
in BorgBase to reclaim logically pruned segments.

Borg append-only access protects committed segments from reclamation; it does
**not** prohibit logical archive deletion. The synthetic SSH test verifies this
distinction. Investigate unexpected missing archives before BorgBase compacts:
compaction permanently removes logically deleted data, including data marked
for deletion by a compromised client. Keep BorgBase account/recovery access
separate from the host's append-only key. See
[BorgBase append-only behavior](https://docs.borgbase.com/repositories/append-only).

For recovery use [the restore procedure](restore.md); for upgrades and schema
compatibility use [the service contract](service-contract.md). Host recovery is
covered in [bare-metal host recovery](host-operations.md#recover-the-host).
