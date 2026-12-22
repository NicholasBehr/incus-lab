# Per-instance backups on Hetzner Storage Box

For the next implementation stages, see the
[backup-admin and service lifecycle plan](backup-admin-plan.md).

This is the original rollout proposal. The [pilot guide](backup-instances.md)
tracks the implemented configuration. The operator subsequently selected
incremental verification for routine captures and a monthly full check combined
with pruning. Those decisions supersede the initial weekly and full-readback
assumptions below. [Service backups](backup.md) describes the shared host setup.

## Decisions and scope

- Start fresh on Hetzner Germany with Borg 1.4.5, server command `borg-1.4`
  over SSH port 23 and `zstd,3`. Create one encrypted repository per deployed
  service identity. Start each history with a new full capture.
- Do not import BorgBase archives, convert old journals, implement a dual catalog
  or dual-write backups. Retain the old tools and credentials separately for
  operator recovery of existing history. Legacy retirement is a separate decision.
- The pinned guest declaration is the only source of schedule participation
  and retention. **No per-instance overrides.** The host defines window times,
  transport, resource limits and maintenance. Instances of a kind at the same
  revision must get identical policies. Rolling deployments can temporarily
  leave instances on different pinned revisions.
- Keep serialized guest capture, full authenticated archive readback, immutable
  image escrow and the existing lifecycle lock for the initial release.
  Getting parallel uploads working does not depend on incremental verification.
- Keep ordinary backup discovery restricted to non-ephemeral production services.
  Preserve fail-closed classification, fenced recovery exceptions, exclusive
  mounts and all existing container and VM storage rules. Only owned volumes
  and recovery metadata enter data archives. Never archive the running root,
  host, external mounts or unattached volumes.
- Full backup exemption for disposable workloads and weaker freshness guarantees
  for reused chunks require separate contract decisions. Neither is enabled by
  this rollout.

## Contract and examples

Proposed addition to [T3's deployment declaration](../guests/t3code/deployment.nix).
Two windows are the proposed pilot. Confirm acceptable interruption times before
enabling the second one because T3 sessions can be interrupted by capture.

```nix
{
  schema = 2;
  # Existing deployment fields omitted.
  backup = {
    mode = "scheduled";
    windows = [ "night" "afternoon" ];
    retention.daily = 7;
  };
}
```

Extend `Spec` and `recovery_spec` in
[the shared lifecycle code](../packages/backup-guests/src/lifecycle/mod.rs).
Use strict typed fields, reject unknown keys, and validate the same normalized
policy during evaluation, enrollment, deployment and recovery. No scheduled
job evaluates an unpinned checkout. Schema 2 requires a policy. A missing,
unreadable or unsupported policy is an error, never permission to skip a guest.
Use a one-time schema-wide transition rule for existing schema 1 deployments
as described under cutover. Keep schema 1 parsing only where a pinned existing
deployment still needs it. No legacy repository format is involved.

| Setting | Proposed behavior |
| --- | --- |
| `mode = "scheduled"` | Require one or more distinct named windows. Manual and lifecycle captures remain available. |
| `mode = "manual"` | No routine windows. Keep enrollment, manual runs and mandatory lifecycle backups. |
| `mode = "disabled"` | Reserved. Reject until a service contract amendment defines eligibility, operator review, upgrade and recovery behavior. Never silently discard previous history. |
| `retention` | Require a nonempty policy. Support `last`, `within`, `daily`, `weekly`, `monthly` and `yearly`. Omitted counts mean zero. Reject negative, fractional, out-of-range or all-zero values and invalid Borg intervals. |
| T3 | Keep only the newest successful data archive on each of seven most recent days with backups, plus any protected recovery pairs. No implicit weekly, monthly or yearly tiers. |
| Other current guests | Initially declare one night window and the existing 7 daily, 4 weekly and 3 monthly tiers explicitly. Review changes per service later. |

Use Borg's retention calculation in the host timezone. Daily retention is
different from keeping the latest seven captures. Four daily windows still
yield one daily point after pruning unless the declaration also specifies
`last` or `within`. Additional rules can retain extra points. Scheduled,
manual and lifecycle data archives participate in the same calculation.
Pin recovery pairs independently for as long as lifecycle recovery requires.
Never count image archives as data points.

The proposed host options below belong in
[the backup module](../modules/nixos/backup-guests.nix). Times are local
Europe/Zurich. Resolve every referenced window during deployment and when
the host configuration changes. Refuse to silently orphan a service.

```nix
services.incusBackup = {
  windows = {
    night = "03:15";
    morning = "09:15";
    afternoon = "15:15";
    evening = "21:15";
  };
  randomizedDelay = "60min";
  maxParallelUploads = 4;
  maxConnections = 8;
  transport.congestionControl = "bbr";
};
```

Use one persistent systemd timer and templated dispatcher per window, with
`RandomizedDelaySec` once per batch and small `AccuracySec`. The four windows
avoid the missing and repeated 02:00 hour in Zürich. Record nominal due time,
actual capture time and successful completion separately. Deduplicate a repeated
local window and coalesce multiple missed windows per identity into one current
capture. A backlog, jitter and a running job can extend the recovery interval.
Report overdue services from the last verified capture, including missed or
failed windows. Targeted deployment backups run immediately and must be fresh
even when a scheduled job just completed.

## Identity, storage and recovery

Use a randomly generated durable service ID, independent of instance name,
Incus UUID, host name, service kind and root fingerprint. Use
`borg/<instance>-<12hex>` relative to the provisioned SSH account directory,
for example `borg/t3-lab-87ac23d419ef`. Use the validated Incus instance name
at enrollment and the first 12 lowercase hexadecimal digits of the service ID.
The guest hostname follows the instance name. Omit the Incus host name and
project from the path because only production services are backed up.
Reserve the path under the lifecycle lock and check for collisions before
initialization. Never adopt a repository based on its name alone. Persist the
original path, full service ID and Borg repository ID for replay and recovery.
A new instance always gets a new ID, even when reusing a deleted name.
Rebuilding a root keeps the ID. Recovery of the original service can reclaim
it only after fencing the original and validating the selected recovery set.
Do not introduce production cloning or automatic rename support.

Persist a root-only record under `/var/lib/incus-backup` per ID. Include:

- Schema, service ID, project, instance name, kind, current Incus identity,
  owned volume identities and generation of the binding.
- Pinned revision, immutable image fingerprint, normalized policy and its
  digest. Treat the record as a validated copy of the declaration. Reject
  divergence from the active deployment or an ambiguous volume binding.
- Repository path and authenticated Borg repository ID, SSH host pin reference,
  credential references, enrollment state and last verified point. Never put
  private keys or passphrases into Git, Nix store paths, manifests or logs.
- State transitions for provisioning, active, retired and failed operations.
  Record intent before external changes, use atomic durable writes and replay
  by operation ID. Refuse a second active binding to a repository or service ID.

Live Incus discovery remains authoritative for capture. Cross-check it with
the registry in both directions. Missing entries, duplicate IDs and unexpected
live services must surface as failures. Use the registry for retired service
history and maintenance only. Never enroll, recreate or redirect a repository
as a side effect of a scheduled run.

Each repository contains separate fingerprinted immutable image archives and
timestamped service data archives. Extend journals, manifests, approved plans,
snapshot descriptions and lifecycle backup proofs with service and repository
IDs and the pinned revision. Bind each completion to the exact data archive
ID, image archive ID and snapshot GUIDs. Recheck identities under the relevant
locks on apply and replay. Reuse an image verification only within a command
and identical repository, archive ID and fingerprint. Accept duplication of
images across repositories. Retain both image and data for every retained pair.

The host registry is disposable during disaster recovery. Independently escrow
the mapping, SSH endpoint and pin, Borg repository ID, passphrase, exported
encryption key, recovery access instructions and source revision references
outside the host. Verify recovery from this material on a blank host. Support
explicit repository selection without local state, authenticated manifest
discovery and disambiguation of reused names by service ID. Reconstruct the
registry under the lock from the approved recovery point and pinned declaration.
A historical manifest alone cannot change active policy. Retain restore fencing,
health checks, explicit data-loss approval and a fresh post-restore backup.

## Implementation sequence

Each increment has a testable exit condition. Keep new production switches off
until the operator completes the rollout checks. The first three increments
can be exercised using disposable repositories before enrolling any live service.

### 1. Establish the security boundary and transport

- In [enroll-service](../packages/enroll-service/src/main.rs), the host module,
  [Borg client](../packages/backup-guests/src/archive.rs) and Python adapters,
  resolve a single explicit repository context per operation. Carry host key
  pinning, port, executable, credential role and cache paths through CLI,
  worker, read, write, maintenance, recovery and export paths. Test the actual
  remote executable choice in both CLI and Python calls.
- Require server-enforced append-only access for unattended jobs. Prefer a
  dedicated restricted SSH key per instance. A service-specific subaccount
  can isolate directories. A shared key is acceptable only with equivalent
  enforced restrictions across its intended scope. Always generate independent
  Borg keys and passphrases. Keep full-access maintenance and recovery credentials
  off the production host, including during bootstrap.
- **Block production adoption** unless the scheduled key cannot rewrite
  repository files, alter its own authorization, compact or remove committed
  data via SSH, SFTP, SCP or other enabled access paths. Test permissions with
  disposable fixtures. Verify separate recovery access can recover a logically
  deleted point before compaction. Repository append-only configuration and
  the earlier unrestricted account benchmark alone do not establish this.
  If restrictions cannot be enforced, keep production on its current provider.
- Package a per-connection TCP congestion-control selector using the tested
  OpenSSH file-descriptor handoff. Validate the destination and port, preserve
  normal OpenSSH authentication and strict host-key checks, and check the
  selected algorithm on the socket. Keep the host default untouched. Make
  unavailability explicit and require a configured fallback or fail preflight
  before quiescing. Test SSH multiplexing and isolation between credentials.
- Persist the rebuildable root-only Borg cache via
  [host persistence](../modules/nixos/persistence.nix). Separate repository
  IDs and security state, preserve stable staging paths and measure warm cache
  hits across actual ZFS snapshots and host reboot. Never treat a cache hit
  as verification evidence.

Exit when synthetic SSH tests cover access boundaries, wrong pins, wrong IDs,
missing BBR, interrupted SSH, cold caches and independent recovery credentials.

### 2. Implement the contract and durable enrollment

- Extend the deployment parser and [deploy-guest](../packages/deploy-guest/src/main.rs).
  Validate policy before mutation. Record old and proposed contracts, surface
  shorter retention in the plan, and activate a change only after successful
  deployment and health checks. Rollback reestablishes the matching pinned
  contract while preserving newer writes and protected pairs.
- Provision a fresh repository under the lifecycle lock using the least
  privileged enrollment path available. Where an operator must create a
  directory, subaccount or key restriction first, stage enrollment and report
  the outstanding step explicitly. Never give the host an account API key.
  Resume an interrupted initialization only with proven ownership. Reject a
  nonempty or mismatched destination. Export and confirm independent recovery
  material before treating the instance as protected.
- Add a journaled enrollment path for already deployed services. Test two
  instances of T3 with one declaration and independent IDs, repository keys,
  credentials, journals and volume sets. Test interrupted initialization,
  registry loss and name reuse. No instance-level policy inputs are accepted.

Exit when provisioning and restart converge on one binding per instance and
policy drift prevents destructive maintenance.

### 3. Route every operation to the bound repository

- Replace the single client in [run_backup_locked](../packages/backup-guests/src/main.rs)
  with one client per validated binding. Start with one worker. Preflight
  each destination before stopping its guest. Keep the current capture,
  resume, full archive readback, image verification and exact snapshot cleanup
  sequence. Keep failed points for replay. Never retry against another target.
- Update [journals](../packages/backup-guests/src/journal.rs),
  [local recovery](../packages/backup-guests/src/local.rs),
  [restore](../packages/backup-guests/src/lifecycle/restore.rs), removal,
  history, verification and recovery export. Qualify caches, temporary mounts,
  worker processes and private SSH control sockets by ID and credential role.
- Bind pre-upgrade, rollback, stopped-service removal and post-restore checks
  to the exact repository and current volume set. Retire the binding on service
  removal only after a verified final backup. Preserve history and escrow.
  Permanent history removal requires its own scoped plan and approval.
- Add read-only inventory and status showing kind, revision, identity,
  effective windows, retention, last verified capture, pending journal and
  next due time. Keep existing command names where practical. Make partial
  results explicit and return failure for incomplete requested scopes.

Exit when one instance can be independently created, backed up, removed and
restored after losing the host registry, without reading another repository.

### 4. Schedule bounded parallel transfers

- Add window selection to [the CLI](../packages/backup-guests/src/cli.rs)
  and planner. Persist due work before dispatch. After acquiring the global
  lifecycle lock, revalidate discovery, resolve pending journals first and
  coalesce missed work. A replayed old point cannot satisfy a fresh deployment
  request. Respect deliberately stopped instances. Never force a stop.
- Replace the current single upload consumer with a bounded pool. Admit work
  only when a worker, connection budget and pool capacity are available.
  One producer captures one guest at a time. Resume it before handing off
  its immutable snapshots. Keep one active point per service and no unbounded
  snapshot queue. Recheck the existing per-pool free-space thresholds before
  each capture, including when earlier uploads stall or fail.
- Keep the global lock through replay, capture, all worker exits and cleanup.
  Keep lifecycle markers blocking on failure. Never run independent lifecycle
  scripts outside `backup-guests with-lock -- SCRIPT`. Use process isolation
  where needed for mount namespaces, environment and SSH workers. Join or
  terminate children on cancellation and prevent orphaned processes writing
  after lock release. Start with one worker, then two, then four after testing.
- Cap actual simultaneous SSH connections per Storage Box at eight, counting
  idle masters, preflights and verification. Close unused masters promptly.
  Reserve two of the provider's ten connections for other operations. Do not
  assume subaccounts increase the limit. One Borg writer per repository.
- Report stage timings, original and deduplicated bytes, observed transfer
  bytes where measurable, worker wait, guest downtime and cache behavior.
  Keep service-level failures visible, allow independent safe jobs to finish
  and return nonzero for a partially failed batch.

Exit when timer catch-up, DST, concurrent manual runs, slow uploads, pool
pressure, process death and reboot preserve exact recovery and connection
bounds. Demonstrate that the host can afford the chosen worker count.

### 5. Scope retention and maintenance

- Replace the hardcoded prune arguments in `archive.rs` with normalized policy.
  Use Borg's own dry-run decisions scoped to service data. Include approved
  policy digest, complete inventory, protected points, image dependencies and
  local snapshot GUIDs in the plan. Revalidate before mutation under exclusive
  lock. Preserve native holds and clone dependencies. Abort on ambiguity.
- Exclude protected data points from deletion even when Borg would expire them.
  If ordinary prune cannot express the protected set, derive an explicit
  deletion list from its preview, subtract protected IDs and apply guarded
  deletions. Retain all referenced images. Only expire unreferenced images
  after successful data retention and a fresh inventory.
- Reconcile local managed lifecycle snapshots only after confirmed remote
  retention. Never remove an image or local recovery point on the strength
  of an unavailable or empty-by-error repository. Freeze retired histories
  by default pending explicit operator disposition. Do not let a reused
  instance name select a retired history implicitly.
- Stagger maintenance across repositories. Initially retain full pre-mutation
  verification and the existing full-check assurance. Avoid duplicate scans
  by combining due verification and retention in one locked operation over
  an unchanged authenticated inventory. Do not reuse a stale success flag.
  Treat monthly full checks as a later policy decision alongside scrub coverage.
- Replace reliance on BorgBase compaction with an operator-only procedure
  using separate access and coordinated exclusion from writes. Verify
  inventory, outstanding incidents and recovery points before reclaiming
  segments. Document the recovery grace period, Storage Box snapshot usage,
  quota alerts and compaction headroom. Alert on stale captures, failed
  maintenance, free space and unverified or missing images.

Exit when T3 retains exactly seven eligible daily points plus required pins,
removed identities remain restorable, and a simulated interruption at each
deletion boundary either reconciles safely or requires operator review.

### 6. Evaluate incremental verification independently

The initial release continues to read every completed archive in full.
The selective prototype detected damaged new chunks and missed a damaged
reused chunk. It is not sufficient evidence for marking a capture complete.

- Specify the maximum acceptable time to detect corruption, response to an
  overdue scrub, scope of retained checkpoints and whether a routine recovery
  point may depend on historical evidence. Document this decision before
  changing the cleanup contract. Keep mandatory full lifecycle verification.
- In a lab-only shadow mode, authenticate the complete manifest, item stream,
  linkage to the retained image and all newly referenced or stale chunks.
  Keep a bounded on-disk ledger keyed by repository identity and chunk ID,
  with expected size, last authenticated read and verification generation.
  Commit evidence only after successful reads. Validate continuity and reject
  rollback or an untrusted ledger. Missing evidence requires full verification.
- Spread reads across **all retained** unique chunks, including old-only
  data and images. Track the oldest evidence, coverage, throughput and missed
  deadlines. Revalidate after repairs, replacement or any discontinuity that
  invalidates evidence. Keep independent repository consistency checks.
- Inject missing and corrupt new and reused chunks, archive replacement,
  interrupted updates, lost ledgers and quota exhaustion. Measure memory,
  metadata traffic and wall time with millions of references. Require full
  restore drills and demonstrated bounded detection before considering opt-in.
  Any uncertainty leaves the full verifier in charge.

## Validation and release checklist

- [ ] Unit and fixture tests cover policy parsing and normalization, CLI scope,
  identity conflicts, plans, image references, retries and failure injection.
  Include two instances of one kind, mixed revisions, same-name replacement,
  independent credentials and a disabled-mode rejection.
- [ ] Extend [timer tests](../tests/backup-timer.nix) and the
  [disposable lab](backup-testing.md) for windows, reboot replay, provider
  command selection, direct credential restrictions and connection accounting.
  CI uses synthetic SSH servers or local repositories only.
- [ ] Execute the real Incus, ZFS and Borg suite sequentially for containers
  and VirtioFS VMs. Exercise SQLite WAL, ownership, ACLs, xattrs, locking,
  mmap, fsync, split images, restore fencing, incompatible upgrades and failed
  rollback. Verify original guest state, Tailscale identity and external mount
  exclusions. The current create/rotate parser supports containers only.
  Exercise VM backup and restore with lab fixtures without claiming new VM
  deployment support.
- [ ] Pass the [complete host loss acceptance test](backup-admin-plan.md#complete-host-loss-acceptance-test)
  before cutover. Use pinned Git sources, interactive administrator-only
  1Password escrow and Hetzner repositories. No host backup or original
  workstation state may be required.
- [ ] Reproduce same-VM CUBIC and BBR comparisons and one versus four Borg
  writers. Measure duration, retransmissions, peak memory, connection count
  and downtime. Never equate parallel SSH bandwidth with one Borg archive.
  External tests require explicit target-specific authorization, remaining
  cumulative budgets, synthetic data and a disposable `test` guest per
  [AGENTS.md](../AGENTS.md). Use the restricted incus-test workflow.
- [ ] Record memory events and T3 restart count before and after heavy work.
  Run builds with one job and one core. Evaluate large image derivations
  separately from realization. Run individual relevant flake checks, including
  `backup-guests`, `backup-guests-plan`, `backup-timer`, `deploy-guest`,
  `enroll-service`, their applicable clippy checks and affected guest checks.
  Follow [release rules](../AGENTS.md) for formatting, guest impact checks
  against the current PR base, version bumps and recovery notes. A schema
  change requiring newer deployment tooling warrants major-impact review.
- [ ] Update [the service contract](service-contract.md), [deployment](deployment.md),
  [backup](backup.md), [restore](restore.md), [host operations](host-operations.md)
  and CLI documentation with final behavior, scheduling, alerts, enrollment,
  recovery and operator-owned maintenance. No rollout based on benchmarks alone.

## Operator cutover and rollback

1. Inventory current active and retired identities, revisions, outstanding
   lifecycle pairs, source pins and recovery records. Confirm a restore with
   the existing tooling. Resolve pending journals and markers under the old
   release. Keep the old release, its source checkout, credentials and history
   accessible separately. Never convert an in-flight journal.
2. Size the box for the first full copy of every service, retained changes,
   duplicate root images, provider snapshots, pending compaction and headroom.
   Measure usable capacity before starting. Reserve time and snapshot space for
   initial uploads. A full box affects every instance.
3. Stage the new host tools with timers off. For existing schema 1 instances,
   use one reviewed transition rule in the parser matching the current nightly
   7/4/3 contract, keyed to the pinned schema. Do not create ad hoc instance
   policies. Deploy schema 2 guest revisions through the normal verified
   lifecycle after initial enrollment. This avoids requiring a new root before
   the first backup. Never apply a future revision's policy to the running root.
4. Rehearse the handoff in the lab. Complete a final verified batch with
   the old release. Pause rotations and old backup and maintenance timers,
   drain all active work and confirm clean journals before switching tools.
   Use a single writer release at a time. Do not begin if the projected first
   copies would exceed any service's allowed gap between verified backups.
5. Pilot a low-impact service. The operator provisions the destination and
   verifies recovery escrow. Under the lifecycle lock, make a fresh quiesced
   capture into its empty repository, verify the data and exact immutable
   image, then validate an isolated recovery. Record the verified cutover
   point. On a failed pilot, reconcile the failed operation before resuming
   targeted backups with the previous release.
6. Complete enrollment and first backups in bounded batches. Maintain a
   cutover checklist of last old and first verified new points. Hand off
   scheduled ownership once per service. Use targeted runs on the new release
   for enrolled services until the entire fleet is covered. Enable window
   timers only after all production bindings validate. Keep old captures
   available until the operator ends the recovery window. Recheck coverage before
   enabling pruning. Increase concurrency only after observing actual load.
7. On failure, stop new scheduling, reconcile any pending work with its owning
   release and preserve both histories. Revert to one worker or the default
   transport if needed. Before reverting a provider, confirm old tooling can
   safely capture the currently deployed revisions and create a fresh verified
   point. If incompatible, keep the new recovery path and repair forward.
   Never restore old data over newer writes automatically. Do not silently
   drop pending captures, remove snapshots or clear lifecycle markers.
8. Retiring the shared BorgBase repository is an explicit operator operation
   after all protected recovery pairs have expired or been released. No
   automatic purge, repository copying or provider migration tool is planned.

## Evidence and outstanding decisions

The earlier synthetic 5 GB runs used one Borg writer with BBR on the uploader.
Hetzner took 160.4 s to create and 88.1 s to read back. BorgBase took 171.6 s
and 165.0 s respectively. Four independent Hetzner writers reached 555 Mbps
on a smaller 320 MB aggregate workload. These are sizing inputs from individual
runs. They do not establish production throughput or credential isolation.

Before rollout, settle the SSH restriction and recovery procedure, the
initial T3 windows, the deployment recovery-pair protection period and the
operator's compaction schedule. The disabled-service exemption and incremental
verification can be deferred without blocking the rest of the implementation.
