# Per-instance Borg backups

Use the [single-terminal backup CLI](backup-console.md) for the workstation-led flow.
The separate commands below also support manual operation and diagnosis.

The bare-metal configuration stages the signed Borg 1.4.5 pilot with timers
off. Follow the [cutover checklist](backup-rollout.md) before activation.
Enabling this mode starts independent histories. Keep
the old credentials and a matching recovery tool available separately. Finish
or reconcile all pending captures before switching. Never send a pending
capture to another repository.

[Workstation diagnostics](backup-admin.md) can check the SSH identity,
authorization file and recovery mechanics independently. The
[signed enrollment guide](backup-signed-enrollment.md) describes the required
handshake. For existing production services go directly to
[controlled onboarding](#controlled-onboarding). The next section covers
the separate manual pilot.

## Credentials and enrollment

Use an independent encrypted repokey, random passphrase and restricted SSH key
for each production instance. Give two instances of the same service separate
repositories, even with identical root images. Both follow their pinned
deployment declaration. There are no per-instance policy overrides.

**Production gate.** Verify server-enforced append-only access with a disposable
account first. Confirm that the backup login cannot use another command, SFTP,
SCP or its own SSH configuration to rewrite committed data, change authorization,
or compact a repository. A Borg client flag or a writable server configuration
alone cannot provide this guarantee. The [Hetzner acceptance test](backup-testing.md#hetzner-append-only-acceptance)
passed with two restricted keys on one disposable account. Repeat the access
checks for the actual configuration before setting `appendOnlyConfirmed`.

Replace the shared credential options only after the security and recovery
rehearsals. Keep the package and enable settings. An example pilot configuration
is shown below.

```nix
services.incusBackup = {
  enable = true;
  package = pkgs.callPackage ../../packages/backup-guests/package.nix { };
  maintenance.pruning.enable = false;
  perInstance = {
    enable = true;
    scheduling.enable = false; # Enable after checking coverage.
    appendOnlyConfirmed = true; # Only after independent server-side testing.
    workers = 2;
    verificationWorkers = 4;
    incremental = true;
    bbr = true;
  };
};
```

1. On an independent workstation, prepare the restricted SSH account on
   port 23 and its parent directory `borg`. Obtain the host's Ed25519
   fingerprint from an independent source. Keep a separate full-access SSH
   identity in a restricted 1Password maintenance item off-host. Record the
   login, host pin and mapping between subaccount paths and maintenance paths.
   Limit each maintenance key to the smallest practical group of repositories.
2. In a private, unrecorded terminal run `sudo backup-guests enroll NAME`.
   Interactive production creation also starts this wizard. It reserves a
   random service ID and generates an Ed25519 key. On the independent
   workstation, check that the Storage Box login starts in `/home` and
   that `borg/NAME-12hex` resolves to the printed repository. Stop if the
   account layout differs. Copy the wizard’s **entire line** into
   `.ssh/authorized_keys` for port 23, including the leading `restrict,command=`.
   No substitutions are needed. On retry, check the existing line for that
   key and avoid duplicates. Preserve unrelated entries. Never register the
   same key without restrictions or in the port 22 format. Keep the account
   password off-host.

   The forced command runs `borg-1.4 serve --append-only` with
   `--restrict-to-repository` and the absolute path of this one repository.
   Verify the installed line before typing `init` or, on resume, `confirm`.
   Successful Borg access alone cannot prove the server enforces the rule.
   The account needs permission to initialize that exact new path. If that
   conflicts with the enforced restrictions, provision the empty encrypted
   repository off-host and use the explicit completion path below.
3. Confirm the independently obtained fingerprint. Type `init` to create a
   new encrypted repository, then `show` to display the recovery record.
   Save the entire record in **one 1Password item per service ID**. Link it to
   the maintenance item, include the restricted login and the recovery
   procedure, and use the ID in the title. The backup SSH key is replaceable.
   Neither a private maintenance key nor a 1Password token belongs on the host.
4. Reopen the saved item and confirm its repository ID suffix. This is an
   operator acknowledgement. The wizard never contacts 1Password. A cancelled
   wizard leaves a reservation and blocks capture. Rerun enrollment to resume.
   If initialization committed before the ID was recorded, independently verify
   the ID and use `sudo backup-guests enroll NAME ACCOUNT@HOST REPOSITORY_ID`.
   This requires a reserved ID and an empty encrypted repository. Install
   `ssh-key`, `passphrase` and `known-hosts` as private root-owned files in
   `/var/lib/incus-backup-credentials/SERVICE_ID/` when provisioning manually.
5. Run `sudo backup-guests run NAME` and check `history NAME --verify`. Use
   `sudo backup-guests recovery-export NAME` to refresh the recovery item
   after changes. Rehearse recovery independently before cutover.

### Pausing and resuming

A reservation records the service ID, live instance and volumes, pinned
revision and image. It is excluded from repository selection until activation.
A second enrollment for the same reservation is refused. While you work on
SSH authorization and escrow, other services can back up. The scheduler
reports the unprotected service and returns a failure so it stays visible.
Rerun the same command to resume. If another operation holds the lock at
activation, retry once it finishes. On a changed deployment, duplicate
repository or unresolved lifecycle operation, inspect the incident first.
Do not discard the reservation or initialize a second repository.

## Controlled onboarding

Stage the signed per-instance configuration with automatic scheduling off.
The shared configuration and per-instance mode are mutually exclusive.
Follow the [cutover checklist](backup-rollout.md)
before changing the writer release. Keep the previous tools and history.

```nix
services.incusBackup = {
  perInstance = {
    scheduling.enable = false;
    workers = 2;
    verificationWorkers = 4;
  };
  maintenance = {
    verification.enable = true;
    pruning.enable = false;
  };
};
```

This fragment supplements the signed configuration. It disables automatic
capture and maintenance timers. Explicit operations remain available.
For each existing service run these commands on the host in order.

```sh
sudo backup-guests onboard NAME --plan
sudo backup-guests onboard NAME
sudo backup-guests migration status NAME
```

Start `backup-admin enroll NAME` on the workstation when the host waits.
Onboarding verifies the deployment and pool capacity, performs signed
enrollment, requests a first full capture when missing, then checks the
remote archive ID and image presence. A matching local completion avoids
a duplicate capture. Investigate a stale or inconsistent record before
proceeding. No shared history is imported. Run `migration status` without a
name to require signed coverage across the fleet. Confirm a pilot restore
and the allowed protection gap before enabling scheduling. Pruning remains
separate and defaults off with signed enrollment. A scheduled prune always performs a full check first.
Review [signed removal approvals](backup-maintenance.md) before enabling it.

For an unused new deployment, inspect `deploy-guest cancel prod NAME --plan`
and run it again without `--plan` to confirm. Cancellation retains the local
reservation record. Once writer preparation begins or a guest exists, the
command refuses to discard the reservation. Reconcile escrow, provider
authorization and host state explicitly.

## Rolling local recovery

Each enrolled service normally keeps one complete ZFS capture across all
owned volumes. `backup-guests status NAME --details` reports its point and
exclusive space. `history NAME` marks matching archives with `+ local ZFS`.
The record in `/var/lib/incus-backup/rolling/NAME/` pairs each set with its
archive ID, manifest and completed journal. Host-loss recovery can use Borg
without this local record. ZFS copy-on-write space can grow to the size of the changed
or deleted data. Monitor both pools, particularly during outages.

1. A remains available while B uploads. Guests resume before transfer.
2. If transfer or verification fails, keep both. The next run reuses B,
   including an already committed archive, without stopping the guest again.
   Writes after B belong to the next fresh capture. Run another backup if
   those writes need immediate protection. Partial captures require inspection.
3. After verification, publish B and commit its journal before retiring A.
   Holds, active restore selections, clones or cleanup errors can leave extra
   snapshots. Inspect warnings and dependencies. A later success retries
   cleanup on canonical volumes. A retained source volume after rollback
   needs separate operator review. Remote pruning does not expire the rolling set.

During service removal, the final stopped capture preserves the snapshot set
you reviewed. The removal worker checks the original inventory again and
accounts separately for the exact new snapshot GUIDs in the committed final
backup. Other changes invalidate the approval. Inspect the lifecycle marker
and remaining snapshots before retrying an interrupted removal.

For each enrolled capture the client checks paths, file types, ownership,
permissions, timestamps, ACLs, extended attributes and links against the
read-only snapshots. It reads local bytes at Borg's recorded chunk boundaries
and compares keyed chunk IDs with authenticated archive metadata. Live Unix
sockets are excluded. Scheduled and eligible manual incremental checks can reuse unchanged files
from the verified predecessor with matching metadata and chunk lists. The
first eligible capture after seven days hashes all local files. The low-level manual runner defaults to full comparison. Missing reuse evidence forces extra reading.

```sh
sudo backup-guests verify NAME --compare
sudo backup-guests verify NAME
sudo backup-guests restore prod NAME --latest --plan
```

`--compare` hashes the latest matching local set against the pinned archive.
It reads remote metadata and cannot establish that the provider can still
return every payload chunk. Plain `verify` reads the full active repository
including older archives. Keep the scheduled full checks and restore drills.
A local clone still requires the pre-restore off-host safety backup.

## Routine operation

`backup-guests status` and `deploy-guest status prod` share one view of the
current deployment. Use `--json` for timestamps in UTC seconds and stable
service IDs. Use `--details` for IDs, retention, the next nominal window,
pending work and a bounded `enroll-service status` check inside running guests.
Guest setup is independent of backup health. Routine checks leave it unchecked.
A changed deployment does not inherit the previous root's capture time.

During a recognized live host activation, `protection` describes local
capture freshness. Check `host_operation` for the transaction ID and phase.
The lifecycle gate stays blocked, remote checks wait and other clients still
get a nonzero health result. Use `deploy host pending` to inspect the operation.
An unknown or abandoned marker still requires reconciliation.

Detailed status reports the next full check from the systemd timer queue and
the local backup reserve for each pool. Capture metrics follow the exact
archive. Logical change compares original Borg input bytes with the previous
recorded successful capture for that service name. This can include metadata
and does not predict provider usage after deduplication. Hash throughput
measures reading and hashing local file contents. Reusing a root receipt and
reusing volume data are independent.

`backup-guests health --json` exits nonzero for missing coverage, pending
work, expired or missing verification evidence, a lifecycle block, a low or
unknown pool reserve, or an overdue capture. Due starts at the nominal window.
The default overdue grace is three hours including timer jitter. Set
`perInstance.monitoring.graceSeconds` to suit the worst-case capture time.
A recent baseline records the last full read used by incremental verification.
It does not establish that every archive remains readable.

`backup-guests doctor` also checks each live repository, the exact latest
verified persistence archive ID and the presence of the paired root image.
It does not download the payload. Use `history --latest` for metadata checks
and `verify` for full active-repository checks. A failed verification is
reported after other active services are checked. Inspect retired history
through the workstation using independent credentials.

Monitoring defaults to the scheduling switch. Local checks run every 30 minutes
after a ten-minute boot delay. The remote check runs daily at noon Zürich
time plus up to 30 minutes. Failures are visible in systemd and the journal.
For external alerts, configure existing notification units on the host.

```nix
services.incusBackup.perInstance.monitoring = {
  failureUnit = "backup-notify.service";
  heartbeatUnit = "backup-heartbeat.service";
};
```

The example unit names are placeholders. Supply the units independently.
The failure unit runs on failed backup, verification, retention and monitor
units. The heartbeat runs only on successful local health checks. Keep
notification credentials outside the Nix store and set a missing-heartbeat
alarm externally. Confirm delivery and loss of heartbeat before cutover.
Host checks measure local pools. Provider capacity and independent audit
dates still require separate monitoring.

The host defines four persistent Zürich timers at 03:15, 09:15, 15:15 and
21:15 with up to 60 minutes of jitter. An already completed capture covers
earlier missed windows of the same deployment. T3 selects night and afternoon
and seven daily retention points. The other current services select night and
seven daily, four weekly and three monthly points. Schema 1 uses that nightly
default during transition. Schema 2 requires a policy. Manual mode requires
an empty window list and still allows explicit and lifecycle backups. Disabled
mode is rejected. Upgrade the host tools before importing schema 2 guests.

The scheduler resolves the declared policy at the exact Git revision of the
immutable image. Keep the deployment checkout and its revisions available.
Guest quiescing is serialized. Up to four workers can stage, upload and read
back different repositories. Start at two and measure memory, ZFS space and
SSH connection use before increasing it. BBR applies only to the SSH socket.
Missing BBR fails the connection before capture. The Borg cache is rebuildable
and separate from the verification evidence.

## Parallel operations

Set `services.incusBackup.perInstance.verificationWorkers` to 1–4 (default 4).
This is a per-command bound for full checks, local comparisons, history,
status, health, doctor, migration checks and retention reads. Set it to 1
to reduce memory and bandwidth pressure. Capture and upload use the separate
`workers` setting. Allow for the combined number of SSH sessions when
running several commands. Each Borg process has its own cache and credentials
for its service. One large service can still determine the elapsed time.
Borg pipelines its chunk requests over one connection per full check.

Full checks and history hold a shared lifecycle lock. One capture runner
can back up unrelated services while they run. A separate exclusive lock
on the service credential directory protects the repository and verification
receipt across the entire job, including supervisor cleanup. With `--wait`,
workers defer busy repositories until ready work has been assigned.
Without it, a busy target reports a failure while other services continue.
A partial result exits nonzero. Guest stops remain serialized. Local snapshot
comparisons, restores, lifecycle changes and pruning require exclusive
access to the host lifecycle lock.

On the workstation, `backup-admin status`, `maintenance --plan` and
`recover-host` use up to four concurrent repository reads after validating
the vault records. Output follows the selection order. All selected recovery
points must pass inspection before credential import. Vault access, approvals,
signing and credential changes remain sequential.

## Watching and interrupting verification

Run `sudo backup-guests verify NAME` to check one active repository. The
packaged CLI writes progress to stderr every 15 seconds on a terminal and
every minute in a service log. Full checks start with repository and index
checks, then report chunks and archives as Borg walks each phase. Counts
describe work within the current phase. Different chunk sizes and server-side
work make them unsuitable for estimating remaining time.

MB received measures remote Borg protocol traffic during the phase, before
SSH transport overhead. MB/s uses the latest interval and the final average
covers the whole check. Fleet totals sum the most recent byte counters for
each repository. The fleet average includes waiting and setup time. Long archive comparisons also report local bytes
hashed and reused. Only the final successful command establishes verification.
Stalled or disconnected transfers can show zero throughput.

Ctrl+C cancels a foreground check. A dedicated Linux supervisor watches the
runner through a process descriptor. If the runner exits, the supervisor
terminates the Borg job and reaps its descendants, including SSH. It keeps
the host lifecycle lock, when held, through cleanup. After five seconds it
escalates termination for processes that have not exited. Remote lock release
depends on the server detecting the disconnect. A killed supervisor or host
loss still requires inspection. A cancelled full check leaves the incremental
baseline invalid until fresh evidence is available.

`--wait` queues for the host lifecycle lock. Borg catalog reads have a separate
ten-second repository lock wait. For a repository lock timeout, inspect other
clients and provider maintenance before retrying. Keep the lock in place
while another operation may still be active. An interrupted lifecycle change
can also leave a durable marker requiring manual reconciliation.

## What verification covers

Borg deduplicates each capture within its own repository using zstd level 3.
Enrollment, restore, removal, explicit `backup run --full` and low-level
`backup-guests run` read all volume data. Rotation does too by default.
Scheduled and public manual runs can reuse a recent verified baseline.
For manual reuse, the service must be signed with matching instance, binding,
volumes and journal and no pending capture. Otherwise expect full readback.
Incremental checks authenticate the complete layout, manifest and configuration and
read the current repository index under the same lock. Only chunk IDs and
sizes from the previous verified archive that still exist in that index are
eligible for reuse. All other volume chunks are fetched and authenticated by
Borg. The journal advances
only after verification. Losing the receipt, pruning its baseline, replacing
the baseline archive ID or exceeding 40 days since a full read causes a full
readback. The reuse map is capped at two million entries per worker. Overflow
chunks take the full read path.

For an eligible signed incremental capture, the host can reuse a previous
full image check for less than 40 days. The policy version, pinned repository,
image name with Incus fingerprint and Borg archive ID must match. The host
reads authenticated image metadata and checks the referenced chunks against
the current index. This cannot detect a damaged payload still listed in that
index. Keep the periodic full checks. Reuse does not renew the image check
date. Missing, changed or stale evidence requires full image verification.
Lifecycle captures and explicit full runs still read the image in full.

A transient disconnect before the Borg reader header can trigger two
reconnects after one and three seconds. Protocol failures, lock timeouts
and errors after the session starts are returned to the operator. A pending
capture follows the journal replay rules on the next run.

### Opt-in root rotation

After signed enrollment and activation of a recurring full check, set
`services.incusBackup.perInstance.incrementalRotation = true;` only if
deferred corruption detection for reused chunks is acceptable. This is
independent of scheduled incremental verification. Leave it off during
migration. Check `backup-guests status NAME --details` for local eligibility.
The live repository check makes the final decision.

A rotation still takes two fresh quiesced captures. Before the rebuild the
baseline must match the latest completed journal for the current deployment.
After the rebuild the baseline must match the protected pre-rotation point
recorded by the lifecycle operation. The service ID, repository, guest UUID,
type and volumes must match. A changed volume layout or pending retry uses
full verification. The new root requires its own verified image.
The signed post-upgrade capture can reuse local file comparisons against
that pinned predecessor across the root change. It checks retained snapshot
GUIDs, datasets, ownership and persistence mappings. When Incus drops
`volatile.idmap.next` or `volatile.last_state.idmap` during a rebuild,
reuse still requires an explicit matching current map and identical other
ownership fields. Changed files still
require hashing. The seven-day full comparison deadline stays in force. A retry via
`deploy-guest resume` uses full verification. The operator can force a fresh
full capture at any time with `backup-guests run NAME`.

### Full checks

Use `backup-guests verify NAME` to check one live per-instance repository,
including retained data. Omit the name for all active repositories.
Unattended pruning checks repositories concurrently in bounded batches.
Each successful check produces an in-memory result tied to the exact
repository, archive IDs and retention decisions. Before deleting anything,
the runner rechecks policy, authorization, snapshots and the Borg inventory.
It applies one service at a time with its own lifecycle marker. A failed
read excludes that service from pruning and fails the command. A mutation
failure stops the operation for inspection. Interactive pruning processes
one service per approval. Between batches the runner releases the lock and
revalidates the next deployments. No time limit is imposed on a single check.
The runner logs lock duration for holds of at least one second.

A listed chunk may have corrupted contents. Incremental verification cannot
detect that until the next full read. On the first of each month at 05:00
Zürich time the maintenance job runs a full Borg data check before applying
the retention preview. It refreshes the verification baseline only for an
unchanged inventory. There is no separate duplicate check timer when maintenance
is enabled. Without maintenance, the monthly verification timer runs alone.
Starting a full check invalidates the old receipt until the check succeeds. A failed maintenance operation can leave a blocking lifecycle marker. Inspect
the incident before resolving it. Monitor both backup and maintenance failures.
A monthly prune means the seven daily rule is applied monthly. Additional
captures accumulate between runs and append-only space remains allocated.

Compaction stays manual. Use the separate maintenance identity on a trusted
workstation, coordinate exclusion with the host lifecycle lock, verify the
repository, inspect unexpected deletions and allow a recovery grace period
before reclaiming space. Do not compact during an incident. Keep provider
snapshots and enough free space for recovery. Image archives are retained
conservatively, including currently unreferenced images.

## Recovery

For signed deployments use the [replacement host procedure](backup-host-recovery.md).
It issues a fresh writer and imports the full identity from the vault without
requiring the original registry. A retired binding must be reauthorized
before restore. A revoked writer cannot list archives. Use the independent
workstation catalog to inspect those histories.

For existing manual deployments use the [restore workflow](restore.md) with explicit recovery access, the
SSH pin, the repository path and `BORG_REMOTE_PATH=borg-1.4`. Use a separate
restricted recovery login for reads. Keep full-access maintenance off-host.
For a manual pilot only, restore the private registry JSON from the recovery
item to `/var/lib/incus-backup/instances/SERVICE_ID.json`, recreate the
restricted SSH credential directory and pin, and restore the deployment
checkout before applying a restore. Use mode 0700 for the directories and
0600 for files. Check the repository ID against the escrowed one before
recovery. Never overwrite another active identity or adopt history by name.
After approved restore the worker updates the Incus UUID and owned mounts
under the lifecycle lock. The usual mandatory fresh backup still applies.
Retired histories are excluded from automated pruning. Migrate to signed enrollment before retirement to support supervised reactivation.
