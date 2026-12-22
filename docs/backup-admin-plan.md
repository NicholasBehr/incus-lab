# Backup administration and production service lifecycle

**Implementation plan.** See [workstation diagnostics](backup-admin.md) for
the phase 1 tools, [pilot operation](backup-instances.md) for phase 2 and
[signed enrollment](backup-signed-enrollment.md) for the phase 3 and 4 pilot. The phase 5 and 6 pilot adds signed creation,
resume, deployment status and [host recovery](backup-host-recovery.md).
The phase 7 [maintenance pilot](backup-maintenance.md) adds signed inventory
review, retired writer denial checks, durable exclusion and local compaction
rehearsal. Phase 8 [verification and retention measurements](backup-testing.md#verification-traffic)
leave lifecycle and retention defaults unchanged. Phases 9 and 10 add
[monitoring and onboarding](backup-instances.md#routine-operation). Phase 11
adds [opt-in rotation verification](backup-instances.md#opt-in-root-rotation)
and repository-scoped full checks. Phase 12 adds [independent audit copies,
signed pruning controls, writer rotation and supervised reclaim](backup-maintenance.md).
Phases 13 and 14 add [migration checks and a release checklist](backup-rollout.md).
The synthetic rehearsal passed. Real provider reclaim acceptance, a monitored
production pilot and operator sign-off remain open. Remaining commands, states and options describe the target. Use the [pilot guide](backup-instances.md) for current behavior.
The [original rollout plan](backup-implementation-plan.md) remains useful for
capacity planning and the shared-repository transition. This plan takes
precedence for new enrollment, maintenance and lifecycle work.

## Outcome and constraints

An administrator with a trusted workstation, Nix, a reviewed checkout and access
to the right 1Password vault can protect a new service, audit the fleet and
recover onto a clean host. Once enrolled, a service can back up, rotate roots
and recover from ordinary scheduling failures while the workstation is offline.
Full-access credentials never reach the host, guests, Nix store or CI.

**Escrow decision (Option B).** Use one administrator-only `incus-lab`
1Password vault. Pin its ID. Keep the Storage Box account, maintenance key,
receipt signer and recovery instructions in separate items alongside one
recovery record per full service ID. Only the trusted workstation interacts
with the vault. Require interactive operator approval, independent readback
and a successful recovery probe before signing activation. No host vault
session, service account, Connect token or forwarded SSH agent. A locked or
unavailable vault leaves enrollment pending without blocking existing backups.

- Keep Borg 1.4.5, Hetzner port 23, remote command `borg-1.4`, encrypted
  repokey repositories, zstd level 3, socket-scoped BBR and bounded parallel
  uploads. Start with two workers. Serialize quiescing and resume before upload.
- One random service ID per production instance lifetime. Use the complete ID
  internally and `borg/<instance>-<first 12 hex>` for the path. Reject collisions
  with live, pending, retired or independently registered paths. A recreated
  name gets a new ID. Guests never select repositories by hostname.
- The pinned deployment declaration owns cadence and retention. Instances
  at the same revision share policy without overrides. Host settings own
  Zürich window times, jitter, capacity, concurrency and verification limits.
  Keep manual mode and reject disabled protection under the current contract.
- Protect only eligible non-ephemeral production services, their exclusive
  /persist and optional /persist-data volumes, and recovery metadata. Preserve
  the separate verified exact immutable image for every retained point.
  Keep test deployments entirely outside production enrollment.
- No new public endpoint, background workstation daemon, cloud control-plane token,
  automatic compaction or deletion of retired histories. No BorgBase import,
  dual writes or in-place conversion of pending journals.

## Starting point and ownership

The original bare-metal host selected shared credentials. See the
[cutover checklist](backup-rollout.md) for the current release.
The manual per-instance pilot generates an exact OpenSSH line, prompts
for confirmation and exports recovery material in a private terminal.
[Deployment](../packages/deploy-guest/src/main.rs) currently creates the
service first, then starts enrollment and a backup only on a TTY.
[Enrollment](../packages/backup-guests/src/registry.rs) requires a live
instance and holds the global journal lock across human prompts. The current
status calculation can count a previous deployment as current while dispatch
compares the full binding. Preserve working pilot data and fixtures.

| Component | Responsibility and implementation boundary |
| --- | --- |
| New portable Rust library in packages/backup-protocol | Versioned messages, identity and path validation, canonical signed payloads, public-key fingerprints, authorization entry rendering, redacted diagnostics and test vectors. No Incus, ZFS, host journals or secrets in ordinary serialization. |
| New packages/backup-admin | Workstation CLI, trusted profiles, Storage Box SSH operations, receipt signing, vault adapter, independent inventory and recovery. No guest lifecycle privileges. |
| backup-guests | Own registry, restricted keys, Borg operations, receipts, journal, maintenance exclusion and restore. Extract enrollment, status and protocol handling from registry.rs and main.rs behind typed interfaces. |
| deploy-guest | Own deployment intent, resource approvals, create/resume/rotate/remove and combined status. Invoke backup-guests through a versioned local interface. Never parse human output or receive recovery secrets. |
| guest-state and enroll-service | Validate persistent mounts and guest identity, perform guest-local provider logins and report readiness. Keep the shared host Borg provider only for legacy mode. |
| NixOS modules and flake | Supply public trust anchors, policies, timers, packages and explicit feature gates. No maintenance secrets, vault tokens or private keys in configuration. |

A workstation is a role. Trust administrator keys and reviewed profiles.
Do not register a workstation hostname, serial number, hardware ID or OS in
the repository registry, escrow or protocol. A replacement workstation can
use the same authorized identities. Use a dedicated SSH agent with explicitly selected public keys. Vault automation requires
the authenticated CLI separately. Keep recovery material independently
secured even when using a file-based SSH key.

Build the CLI per target without evaluating Linux guest images. Supply
Borg, OpenSSH and the drill runtime through the pinned package. Keep native
vault integrations outside Nix. See the [platform matrix](backup-admin.md)
for tested and evaluated targets.

## Operator workflow

The following commands illustrate the proposed interface. Use an approved
checkout revision before granting it access to the agent or vault.

```sh
# Workstation, once per trusted profile
nix run .#backup-admin -- doctor
# Prepare the public profile described in the signed enrollment guide.

# Host
sudo deploy-guest create prod immich IMAGE --plan
sudo deploy-guest create prod immich IMAGE

# Workstation, while the host reports a pending request
nix run .#backup-admin -- enroll PROFILE.json immich

# Host, if the original terminal was closed
sudo deploy-guest resume prod immich
sudo deploy-guest status prod
sudo deploy-guest status prod immich --json
sudo backup-guests status immich
```

The create plan shows release, image, storage, downtime, policy, repository,
required logins and the point at which real data can arrive. Resume the exact
approved plan or require a new preview if it changed. A second create with
different inputs must never adopt or replace an in-progress operation.

Use stable output states and next commands. For automation provide versioned
`--json` with operation ID, phase, reason code, retryability and next action.
Reserve exit 0 for the requested outcome, 2 for usage, 3 for pending operator
action, 4 for a safety block and 1 for execution failure. Scope this contract
to new operations or explicitly version it for existing callers. Keep existing
host units compatible. No TTY fallback to implicit approval, secret printing
or a successful but unprotected create.

```text
SERVICE    RELEASE  HEALTH   PROTECTION       LAST POINT     NEXT ACTION
immich     2.0.0    healthy  first backup     never          uploading 42%
t3-lab     2.0.0    healthy  protected        2h ago         15:15–16:15
t3-dev     2.0.0    pending  authorization    never          enroll on workstation
```

Show progress only when measured. Distinguish last local capture, last remote
catalog observation, last full read, last access audit and last recovery drill.
Show stale or unknown evidence explicitly. Keep short IDs and local times in
tables, full IDs and UTC timestamps in details and JSON. A failed service must
retain a row. Status must work during long operations and incidents using a
consistent read-only snapshot. Do not clear a marker or open a remote
connection just to display local status.

## Trust bootstrap and transport

1. Set up the workstation profile with the expected host SSH identity over Tailscale,
   storage login, provider fingerprints for each tested port, account root,
   allowed prefix, vault ID and maintenance key fingerprint. Verify pins
   independently. Keep the profile recoverable off the laptop. A host request
   may reference a profile but cannot supply a destination, executable, vault,
   arbitrary options or absolute path for the administrator to trust.
2. Use separate receipt signing, storage administration and writer identities.
   Require interactive selection through a dedicated SSH agent for administration.
   Keep maintenance private keys off the host and never expose a general agent.
3. Use existing checked Tailscale SSH as admin to invoke a fixed unprivileged
   relay from the workstation.
   Only an operator-approved root wizard can create the named Unix socket.
   Require the admin UID, signed challenge responses and an ephemeral encrypted
   recipient. No new SSH policy, host account, network service or sudo grant.
4. Bootstrap the administrator verification public key through reviewed host
   configuration. Use an established signature implementation such as OpenSSH
   SSHSIG with a dedicated namespace and pinned signer. Sign exact versioned
   bytes with deterministic encoding. Reject duplicate fields, unsupported
   versions, wrong purpose, expired challenges, reused nonces and mismatches.
   Test signing with the chosen workstation agent early. Keep a separate signing key
   if agent support differs. Document signer rotation, revocation, overlap
   and recovery using a trusted console.
5. Treat the host and all returned strings as untrusted inputs on the workstation.
   Reconstruct the expected command locally. Require an operator to approve
   the displayed host, service, ID, path and key before any storage mutation.
   Use bounded parsing, fixed subprocess arguments and allowlisted endpoints.
   Reject symlinks, path traversal, terminal control characters and unsafe
   archive paths. A compromised host can still submit bad data, expose its
   own passphrases or logically prune history. Independent evidence helps
   detect these events. It cannot guarantee future behavior or protect
   against provider or maintenance-account compromise.

## Durable state and locking

Maintain separate records for deployment intent, backup reservation, active
binding and backup journal. Keep the current binding format readable. Use a
versioned reservation outside active discovery until activation. Store secrets
only in the root-private credential directory. Persist transitions through
exclusive creation or atomic replacement, directory sync and generation
checks. Record intent before remote side effects and reconcile after a crash.

| Durable milestone | Evidence before advancing | Safe retry |
| --- | --- | --- |
| Reserved | Host, project, name, kind, full ID, pinned revision/image, normalized policy, expected volumes, operation ID | Reuse matching reservation and key only |
| Authorization pending | Writer fingerprint and fresh challenge | Reissue challenge without regenerating key |
| Authorized | Workstation verified exact entry and host verified access boundaries | Recheck entry and pins on drift |
| Initialized | Newly created encrypted repository, pinned full repository ID | Reconcile interrupted init independently, never blindly reinitialize |
| Access verified | Bound probe, transaction observation and signed receipt | Reconcile that exact probe or quarantine |
| Escrow confirmed | Vault item read back and recovery material tested independently | Look up by stable identity, reject ambiguous items |
| Bound | Live Incus UUID, kind, exact image/revision and exclusive volume identities match intent | Revalidate before publishing one active binding |
| Protected | First cleaned, verified recovery pair for the binding | Replay the existing journal before recapture |
| Retired | Final verified point and confirmed absence of live service | Track writer revocation separately until verified |

Store the request generation, selected profile, key fingerprints, repository
ID, evidence timestamps and signed receipts. Store no vault secret in a
receipt. Keep mutable UUIDs, mounts, current deployment and last capture out of
the durable root of recovery identity. Reconstruct them from authenticated
manifests and live validation. Retain off-host records mapping historical
service IDs to repositories even after a name is reused.

- Use short global lock sections to reserve, validate and commit enrollment
  transitions. Use a per-service operation guard and generation check during
  remote work. Never wait for a human, workstation, agent approval or vault while holding
  the global lock. Establish one lock order and prohibit reacquiring the
  global lock while holding a subordinate guard. On return, re-read state
  and compare identities before committing.
- Keep actual host mutations synchronous through `backup-guests with-lock`.
  Preserve durable lifecycle markers and journal recovery. An intentional
  pause occurs only between completed mutations. A failed mutation remains
  blocked until the operator inspects and resolves its specific operation ID.
  A pending reservation cannot excuse an unbound live production guest.
- Dispatch healthy services independently and report incomplete protection
  loudly. Use one eligibility function for plan, status, dispatch and lifecycle
  freshness. Include deployed revision, image, repository, service ID and
  volume/instance checks. Keep last historical point visible across changes.
- Cancellation never silently deletes a repository or key. Preview cleanup,
  revoke only the exact pending entry, retain evidence of any remote writes
  and require explicit reconciliation of orphaned resources. Keep retired and
  cancelled IDs unavailable for accidental reuse.

## Enrollment protocol

### 1. Reserve and authorize

The host generates an Ed25519 writer locally. Send only the public key and
bounded request metadata to the workstation. The workstation recomputes the validated path
and the exact [tested authorization](backup-testing.md#hetzner-append-only-acceptance).

```text
restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/INSTANCE-12HEX" ssh-ed25519 PUBLIC_KEY
```

Verify the login's actual path mapping. Stop on a different layout. Inspect
all relevant OpenSSH and RFC4716 registrations by key fingerprint. Refuse
unrestricted duplicates, unknown ambiguous entries and conflicting bindings.
Never use the generic [Hetzner key installer](https://docs.hetzner.com/storage/storage-box/ssh-keys/add-ssh-keys/)
for this writer because it installs both port formats.

Read the original authorization file and mode, retain a private recovery copy,
show the proposed one-entry diff, serialize administrators, detect concurrent
changes and verify the result after writing. Prove safe replacement semantics
on a disposable Storage Box first. If provider primitives cannot safely
preserve unrelated access, default to operator installation and automatic
readback. Never overwrite a changed file with a stale copy. Test a second
maintenance login before closing the original session. Report residual access
on any failure. Restrict initial provisioning to the parent directory and a
fresh path. Existing pilot histories use a separate adoption flow.

### 2. Verify the writer and initialize

From the host use only the selected restricted key. Check Borg compatibility,
pinned host identity and explicit denials for ordinary command execution,
SFTP, SCP, port 22 authentication and a known out-of-scope synthetic canary.
Use a dedicated empty fixture for the isolation test, never another service.
Distinguish forced Borg responses from shell execution. Timeout, unsupported
subsystem, wrong host key, missing canary and network failure are inconclusive.
Stop on unexpected access. Never probe destruction, repair or compaction
against real history.

Initialize through the restricted key with a fresh random passphrase and
encrypted repokey. Persist the full repository ID and verify empty inventory.
On uncertain completion, require independent matching evidence before
resuming. After initialization reopen with the ordinary production client,
without a client-requested append-only flag. Use a random, bounded synthetic
payload tied to the challenge. Record its expected hash, archive name and ID.
Protect this temporary archive from normal discovery by keeping the repository
unbound. Resume accepts only the recorded probe and expected inventory.

### 3. Independently check enforcement and escrow

Immediately before the probe the workstation records the repository ID, configuration,
inventory and transaction log boundary. Keep other writers excluded. Verify
the installed forced command, ordinary repository configuration and fresh
transaction advance during the probe. Correlate with the independently
observed new archive ID and challenge contents. Check the entry again.
[Borg's transaction log](https://borgbackup.readthedocs.io/en/1.4.5/usage/notes.html)
records transaction numbers and times. It does not identify an SSH key or
archive, and [append-only mode](https://borgbackup.readthedocs.io/en/1.4.5/usage/serve.html)
still allows logical deletion. Report exactly what was observed. Neither
a successful compact exit code nor a log entry alone proves enforcement.

Send the recovery package through the authenticated encrypted channel to
the approved workstation only. Use a private pipe to the vault adapter. Keep secrets
out of argv, ordinary environment variables, logs, stdout, shell history,
clipboard, checkout, build outputs and diagnostic JSON. Disable tracing,
bound memory and clear private temporary state on success or failure.
Validate the [1Password item creation workflow](https://developer.1password.com/docs/cli/item-create/)
with synthetic material first. If secure noninteractive input is unavailable,
use a private operator-assisted import with independent readback. Never
downgrade silently to terminal output or plain temporary files.

Create one recovery item per service ID in the configured vault. Include
schema, service/host identity, repository URL and ID, server path mapping,
Borg version and encryption mode, exported key, passphrase, trusted pins,
source repository, recovery instructions and a reference to the separately
controlled maintenance item. Keep the writer private key replaceable. Use
vault and item IDs for subsequent reads. Resolve ambiguous create failures
by looking up the full identity before any retry.

Read the item back in a fresh client environment with empty Borg state.
Verify the key export and passphrase against the expected repository ID and
extract the probe byte for byte. Exercise key import on a disposable copy
with its stored key absent, since normal repokey reads can succeed without
using the export. Never overwrite a live repository key to test escrow.
After success remove only the exact probe logically through the restricted
writer, verify an empty visible catalog and record the final inventory.
A crash during cleanup must be distinguishable from an unexpected deletion.

Return signed evidence binding profile, host, operation ID, generation, full
service and repository IDs, absolute path, host and writer fingerprints,
challenge, probe ID, transaction observation, escrow item reference, checks,
issue time and expiry for acceptance. Verify it once on the host. Keep the
receipt and independent copy for audit. Do not allow `init`, `confirm`,
manual completion, a global Nix boolean or an ID suffix to bypass this gate
in enforced mode. Keep the existing provider acceptance gate separate.
Invalidate affected evidence on key, endpoint, signer or repository changes.
A stale periodic audit raises an alert without stopping healthy backups.
An observed access violation blocks the affected writer and escalates.

## Production lifecycle after enrollment

| Event | Required behavior |
| --- | --- |
| Import | Verify release provenance and immutable fingerprint. Resolve the pinned contract before provisioning. Reject unknown policy or project. |
| New create | Reserve and escrow before live provisioning. Under the lifecycle lock create exclusive volumes and instance, initialize mounts and markers, verify identity and publish binding. Keep application ingress and authoritative writes gated until ready where supported. |
| Guest setup | Guide the operator into guest-local enroll-service. Do not proxy app secrets through the workstation backup tool. Report infrastructure, provider and protection readiness separately. Do not leave initialized volumes indefinitely uncovered while waiting for logins. |
| First point | Take a verified bootstrap capture once bound. If enrollment changed persistent state, take a fresh point after provider setup before declaring deployment complete. Reuse a single point when setup completes before capture. Keep incomplete services visible and eligible for protection. |
| Existing production | Reserve against the discovered UUID, pinned image and volumes. Verify these again at activation. Keep the old recovery path intact and account for the interval between old and new points. Do not recreate the guest. |
| Existing pilot repository | Require the current pinned identity, known history and independent authorization audit. Use a normal fresh verified capture for transaction evidence and a controlled recovery drill. Never initialize, empty or inject a probe into live history. |
| Scheduled backup | Resolve pinned policy, process outstanding journals first, quiesce both volumes together, resume, upload, verify and publish. A missed window is covered only by a matching fresh point. Monitor failures, last success, full-read age and snapshot pressure. |
| Rotate | Preview resource, compatibility, policy and retention changes. Require a fresh verified capture and retained previous exact image under the existing lock. Preserve volumes, identity and Tailscale state. Revalidate health, update binding and schedule a point for the new deployment. Preserve later writes on rollback. |
| Restore | Select by service ID, repository ID and point. Validate plan, existing-service safety backup and exact image. Fence retained roots, restore exclusive volumes and validate health. Refresh binding under lock and complete mandatory post-restore backup. Show restored-but-unprotected separately if it fails. |
| Retire | Stop gracefully, take final verified backup while stopped, retain image, remove approved resources, confirm absence and retire binding. Exclude from automatic pruning. Request independent revocation of the exact writer and verify denial before retiring local credentials. Preserve independent recovery access. |
| Reactivate | Require explicit historic ID, check name conflicts, provision and verify a fresh writer before the mandatory post-restore backup. Never reactivate retired credentials implicitly. Keep permanent history destruction outside routine removal. |

For revoked writers, host history must distinguish unavailable live access
from an empty repository. Provide the independent catalog and an explicit
recovery-reader path for retired histories. Handle writer rotation with a
new key, verified overlap, cutover, old-key denial and updated evidence.
On compromise, revoke first and show the protection gap. Treat Borg key or
passphrase changes as separate escrow revisions with a tested recovery path.

### Performance and retention

Keep manual and lifecycle full readback as the shipping default until a
separate verification change passes review. Measure the pilot by phase
including downtime, bytes uploaded and read back, baseline hits, CPU, memory,
ZFS space, SSH sessions and time under lock. Full verification dominates a
large unchanged point. Optimize bytes read without reusing an old capture.

For opt-in rotation verification, retain a fresh quiesced capture,
full authenticated layout and configuration checks, exact image verification,
a pinned same-repository baseline and authenticated reads of all new chunks.
Invalidate receipts on failed checks, changed archive IDs, unavailable
baselines, excessive age or inconsistent inventory. Fall back to full reads
on uncertainty. Index membership cannot detect corruption of reused data.
Keep full checks monthly and the pilot's 40-day bound. Retain full lifecycle
verification if the residual corruption risk is unacceptable. Never relax
the fresh backup requirement for speed.

Keep monthly full verification followed by logical prune initially. Evaluate
daily or weekly logical pruning separately with retention previews. Protect
pending points, verification baselines, required rollback pairs and referenced
images. Keep a reviewed minimum recovery grace period. Logical pruning does
not reclaim physical space. Show projected space exhaustion and reserve
capacity for new captures, snapshots, recovery and compaction.

### Independent maintenance

- `backup-admin status` and `audit` compare current authorization, pins,
  transaction progress, inventory and escrow coverage with the last trusted
  observation. Keep signed, versioned inventories and audit records off-host
  in independently recoverable storage. Record IDs and timestamps, never
  payloads or credentials. Do not trust the host as the sole inventory source.
- `maintenance --plan` lists expected retention changes, unexplained losses,
  recovery holds, provider capacity, full-check age and last drill. Missing
  baseline, suspected compromise or unreviewed deletion blocks compaction.
  In an incident preserve the original, recover on a separate copy and
  investigate before any unrestricted write.
- `compact SERVICE_ID` requires explicit approval of one repository and an
  unchanged plan. Coordinate a synchronous host-side maintenance helper under
  the lifecycle lock. Persist a durable exclusion before acknowledging the
  workstation. Recheck repository ID, independent inventory, grace period, recovery
  evidence and full verification immediately before compaction. Use the
  maintenance identity on the workstation only. Validate surviving archive IDs and
  recovery pairs afterward. Persist evidence before releasing exclusion.
- A disconnected workstation or uncertain remote command leaves a blocking marker.
  Never resume writers on a timeout alone. Reconnect, establish whether the
  remote operation ended, inspect inventory and resolve the exact operation.
  A lost host requires confirmed fencing of the old writer before recovery.
  Measure whether workstation checks would cause excessive WAN readback.
- Keep routine uploads independent of workstation availability. Surface outstanding
  audits, revocations and capacity warnings on the host. Schedule operator
  reviews monthly and isolated restore drills quarterly as proposed defaults.

### Host and workstation loss

Provide `backup-admin recover-host --plan` and an operator-only host import
path. Bootstrap a clean trusted host, verify its new identity independently,
revoke or fence the previous writer, restore the reviewed checkout and public
trust configuration, and enumerate escrow by full ID. Restore one service
first. Verify the pinned repository, manifest and image, provision a fresh
restricted writer and reconstruct the registry from approved metadata.
Rebuild only the runtime binding after live validation. Restore through the
existing supervised worker and verify a new recovery point. Never copy
a maintenance private key, blindly trust old mutable registry JSON, or
silently select a similarly named service.

Rehearse with the workstation cache, original host, old SSH writer and local Borg
cache all unavailable. Document recovery of 1Password access, SSH/signing
keys, profiles, inventory, pinned source and tools from an independently
secured offline kit. Ensure recovery does not depend on Tailscale, Git or
another service hosted solely on the failed machine. Include an authenticated
local console or offline transfer procedure for bootstrap. Test loss and
replacement of the workstation separately, including revocation of its old access.

### Complete host loss acceptance test

**The operator accepted the host-loss evidence on 2026-12-22.** Production cutover and hosted compaction still have independent gates.
The [fresh-disk drill](backup-testing.md#fresh-disk-host-loss-drill) passed
on three disposable VMs on 2026-12-21 with synthetic storage and vault.
The [Hetzner rehearsal](backup-testing.md#hetzner-host-loss-rehearsal)
also passed with a mock vault and relay. The [live workstation rehearsal](backup-testing.md#live-workstation-rehearsal)
restored both guest types using the real test vault, Tailscale SSH and
Hetzner. Independent readback passed with the replacement offline and its
writer rules removed. A second reader rebuilt the catalog and recovered
both scheduled markers without a saved profile, receipts or Borg cache.
The full host import used prior receipts. A full live import and restore
from a fresh workstation remains an optional extension to this evidence.
Prove that a replacement host and a fresh administrator workstation can
recover protected services using only independently available pinned Git
sources, administrator access to 1Password and Hetzner repository contents.
The host itself has no backup. An offline bootstrap kit may carry copies of
these inputs but must supply no additional service state.

1. In disposable infrastructure, enroll a container and a VirtioFS VM using
   real Incus, ZFS and Borg. Include both persistence mounts, an excluded
   external mount, two instances sharing a contract and a retired instance
   with a reused name. Capture verified data and paired images. Keep expected
   checksums and identities in the test harness for assertions only.
2. Isolate the source host and original workstation. Start with fresh disks
   and empty client state. Deny access to old pools, snapshots, host identity,
   registry, journals, writer keys, caches, profiles and workstation receipts.
   Bootstrap the replacement from reviewed sources via console, verify its
   new identity and re-enroll networking independently. Fence the old host
   and revoke old writers before bringing recovered services online.
3. Rebuild the catalog from the vault and authenticated off-host manifests.
   Match full service and repository IDs, pins, archive IDs and exact image
   fingerprints. Recover one service while another repository is unavailable.
   Reject ambiguous names, wrong credentials, mismatched escrow and missing
   images before activation. Interrupt import and retry without duplicate
   bindings or new repositories.
4. Restore both guest types under fencing. Compare bytes, ownership, ACLs,
   service identity and application health with the fixture. Verify external
   data and mutable roots were excluded. Rebuild runtime bindings under lock
   and reapply the pinned service contract. Confirm retired history remains
   separate and the prior recovery points remain readable.
5. Verify fresh append-only writers and denial of the revoked keys. Disconnect
   the workstation and vault. Require a scheduled backup for each recovered
   service and independently restore a changed sentinel from each new point.
   Record recovery times, selected recovery points, checksums, fault outcomes
   and cleanup without secrets in [test evidence](backup-testing.md).

Use synthetic repositories and a fake vault in CI. Record the separately
authorized hosted rehearsal with a disposable test vault and isolated test
storage before closing this gate. Follow the test matrix below. A loopback
drill or successful enrollment alone cannot close it.

## Delivery sequence and acceptance gates

Each slice should be reviewable and independently reversible. Keep production
settings unchanged until the final operator cutover. The first two slices
can proceed independently.

| Slice | Deliverable | Exit evidence |
| --- | --- | --- |
| 1. Feasibility | Portable CLI skeleton, doctor, disposable SSH/Borg fixture, 1Password test vault and native workstation probe | Demonstrate agent selection, authorization readback, transaction delta, secure vault round trip, fresh-state extraction and interrupted retry. Record unsupported capabilities before designing around them. |
| 2. Host correctness | Fix enroll help dispatch, unify status and eligibility, isolate reservation state and split prompt locking | Help without configuration, pending rows, concurrent scheduling during prompts, unchanged lifecycle failure blocking |
| 3. Protocol | Shared types, trust setup, scoped bridge, signed receipts, durable operation journal and redaction | Cross-platform golden fixtures, malicious input rejection, wrong signer/recipient and replay tests, secret-free diagnostics |
| 4. Enrollment | Workstation authorization, restricted probe, escrow adapter, enforced mode and pilot adoption | Fresh enrollment, cancellation at every transition, duplicate-key prevention, credential rotation and no bypass through legacy completion |
| 5. Deployment | Create plan, reservation before provisioning, resume, guest setup, first point, status and noninteractive contract | Real nested container and VirtioFS VM create, rotate, restore, retire and same-name recreation with independent repositories |
| 6. Recovery | Independent catalog, revoked-writer restore, bootstrap import, offline kit and operator runbook | Pass the [complete host loss acceptance test](#complete-host-loss-acceptance-test) for both guest types |
| 7. Maintenance | Audit, revocation, inventory review, exclusion protocol and manual compact | Unexpected deletion blocks reclaim, interrupted maintenance stays blocked, isolated rollback and surviving data verified |
| 8. Performance | Benchmark lifecycle reuse and more frequent logical retention independently | Publish full vs incremental results and corruption coverage. Ship only approved behavior behind separate switches. |
| 9. Operational correctness | Shared health evaluation, staging switches, monitoring and independent fleet verification | Test expired and replaced evidence, a failed repository, retired credentials, disabled timers and alert hooks |
| 10. Operator experience | Interactive public profile, session selection, onboarding, safe cancellation and detailed status | Test profile collision, independent trust checks, a cancelled reservation and both guest types |
| 11. Lifecycle performance | Bound full checks, optimize verification under lifecycle guarantees | Exercise large data and measure lock duration |
| 12. Maintenance and custody | Independent evidence, enforceable holds, credential rotation and hosted reclaim | Verify recovery and interruption before enabling reclaim |
| 13. Migration rehearsal | Existing shared services to new repositories | Measure protection gap and demonstrate rollback |
| 14. Rollout | Release notes, migration checklist, monitored pilot and rollback rehearsal | Operator signs off on recovery, capacity, allowed protection gap, credential separation and failure handling before changing the host |

### Test matrix

1. Unit and contract tests for canonical messages, bounds, paths, unknown
   fields, malicious comments, SSH key formats, duplicate registrations,
   expired evidence, changed host pins, wrong vault, mismatched IDs, unsupported
   revisions and concurrent operations. Verify help and JSON remain stable.
2. Run the same transcript on Linux and macOS. Fake the vault in CI and use
   disposable local Borg repositories or synthetic SSH servers only. Verify
   known test secrets never appear in process arguments, logs, public
   artifacts, receipts or release closures. Exercise a locked vault, refused
   agent request, interrupted write and independent item readback.
3. Inject failure before and after each external side effect. Retry from a
   new process. Assert one identity, one intended authorization, one vault
   record, no stray visible probe and no enrollment of the wrong repository.
   Test a second operator editing authorization concurrently and a stale
   deployment approval. Exercise pending backups during unrelated enrollment.
4. Extend [the host lab](backup-testing.md) and
   [interactive fixture](../tests/hostlab-instances.py). Use the incus-test
   skill and restricted outer test project for disposable infrastructure.
   Exercise real Incus, ZFS and Borg for containers and VirtioFS VMs, two
   instances of one service, guest login delays, lost SSH, root rotation,
   paired restore, retired-name collision, missing pins and disk exhaustion.
   Verify volume ownership, external mount exclusion, downtime, recovery
   bytes and continued scheduled backups with the workstation offline.
5. Test missing, corrupt and reused chunks, changed baseline, failed monthly
   check, missed windows, policy changes and pruning near protected points.
   Distinguish corruption detected immediately from corruption deferred to a
   full check. Require a new capture before destructive lifecycle changes.
6. Repeat hosted acceptance only with explicit target and purpose approval,
   confirmed cumulative transfer and storage budgets, fresh scoped credentials
   and isolated synthetic fixtures inside a disposable Incus test guest.
   Agent-run hosted rehearsals must use those disposable test guests.
   Direct rehearsals outside them are operator-run. Preserve other access, verify cleanup and report
   residual credentials. Stop on authorization drift. Earlier Hetzner results
   support the design but do not certify this new implementation.
7. Run changed Rust formatting, package tests and Clippy, changed Nix formatting,
   focused flake checks individually and guest impact checks against the PR
   base. Follow the memory limits and release rules in [AGENTS.md](../AGENTS.md).
   Record exact commands, versions, resources, results and skipped platforms.
   Never claim Darwin support from a Linux evaluation alone.

## Operator cutover and rollback

- Inventory every current production identity, history, accepted protection
  gap and capacity requirement. Confirm recovery of the old shared repository
  with its pinned tools. Establish the administrative profile, independent
  evidence store, safe credential handling and emergency access first.
- Rehearse the [existing cutover checklist](backup-implementation-plan.md#operator-cutover-and-rollback)
  in the lab. Require a final verified old batch, drained journals, one writer
  release at a time, bounded new batches and per-service last-old/first-new
  timestamps. Keep timers off during the controlled switch. Do not exceed
  agreed coverage gaps. Keep the old recovery path independently usable.
- Pilot a low-impact service. Require access evidence, independent escrow
  readback, first full recovery pair, isolated restore and a second scheduled
  point before expanding. Enable fleet timers only after every live service
  is accounted for. Enable pruning separately after reviewing previews.
- On failure pause affected scheduling, preserve both histories, receipts,
  snapshots and journals, reconcile with the owning release and restore safe
  scheduling within the agreed gap. Revert only to a compatible writer that
  can verify the current deployment. Otherwise repair forward. Never disable
  enforcement just to complete enrollment or overwrite newer writes.
- Resolve before production activation the supported target architectures,
  provider authorization update semantics, custody and recovery of signing
  keys, independently retained inventory location, maximum coverage gap,
  capacity thresholds, rollback hold duration and acceptable verification
  risk. These are rollout decisions, not prerequisites for the lab prototype.

**Definition of done.** A clean workstation can provision and independently
audit a service. A clean host can recover it from escrow. A lost workstation does
not interrupt scheduled protection. Interrupted operations can be resumed
or explicitly reconciled without duplicating credentials or losing history.
Both guest types pass the real lifecycle matrix. Recovery evidence survives
host loss and precedes any irreversible maintenance.
