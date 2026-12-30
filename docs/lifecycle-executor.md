# Autonomous deployment and lifecycle design

Decision proposal for the [deployment experiment](deployment-contract.md).
The [service contract](service-contract.md) remains authoritative. The only
new Incus executor is a disposable test fixture.

## Ownership

Keep one reviewed deployment inventory, one immutable release catalog and one
provisioning grant per deployment. They change at different rates.

- A release describes a system, architecture, version, compatibility,
  closure, checks and image or ISO digests. Build the closure once per
  distinct Nix derivation. Derive the install artifact and tests from it.
  Promote the exact tested outputs. A test module that changes the system
  produces a different closure. Run final acceptance on the shipping artifact
  with runtime fixtures. Cache by derivation and verify actual reuse before
  promising CI savings.
- The inventory assigns stable IDs, resources and policy. Never bake a pool,
  deployment secret or machine identity into a service release. Use the
  [shared host experiment](../tests/shared-host/README.md) as the starting
  point for compatible physical and virtual hardware. Keep driver coverage,
  boot signing, pool identity and installation plans explicit.
- Provisioning binds an installation to a deployment, storage, writer and
  protection scope. A release change alone never needs a new grant. An
  installation replacement always requires fencing and a fresh grant.
  Separate the durable provisioning reservation from each execution attempt.
- The administrative client pairs hosts, provisions deployments and handles
  exceptions such as transfer, revocation, recovery and retirement. Keep Borg
  recovery material per deployment in independently verified 1Password escrow.
  Retain the repository identifier, location, key export, passphrase and
  recovery procedure independently of the host and of the release publisher.
  Test recovering with just escrow and recovery storage access.
- Both host types pull verified releases on boot and a jittered timer. Kafka
  may wake the same loop. No command or credential is accepted from a hint.
  Only Incus hosts reconcile assigned service containers. A VM running a host
  OS follows the host contract. Avoid arbitrary recursion and a second
  controller for that VM's internal state.

Use one release stream. Resolve the newest eligible compatible release once
per operation and pin every intermediate step. Keep the installed version,
failed fingerprints, rollback hold and recovery pair outside desired
inventory. Preserve holds and incidents in recovery metadata independently
of disposable host state. Unknown history after reinstall blocks automation.
Restore the paired version first and require review before lifting a hold.

## Concurrency and cutover

The [current runner](../packages/backup-guests/src/automatic.rs) already uses
parallel repositories and parallel guest upgrades. Its scheduled path waits
for the batch of pre-upgrade receipts. Post-upgrade captures share a single
writer. Preserve the host lifecycle lock, synchronous execution, journal and
operator resolution semantics. The proposed optimization is a bounded queue
inside the existing locked supervisor. First prove the new scheduling under
that lock. Do not release it around background work or run a second writer.

1. Fetch, authenticate and cache releases ahead of the maintenance window.
   Preflight capacity and eligibility while the old application serves.
   Prioritize backup deadlines. Limit concurrent image work, network
   connections and aggregate ZFS space including changed blocks.
2. Under the lifecycle lock, journal the selected work. Serialize guest
   quiescing, capture the protected volumes together and resume promptly.
   Transfer from immutable snapshots. Upload and verify independent
   repositories concurrently. Retain each capture until its journal commits.
3. Dispatch each ready deployment as soon as **its own** fresh recovery
   receipt and staged release are available. Other deployments can continue
   uploading. Recheck current authority, policy, journal, live instance UUID
   and generation, image, revision, role-to-volume identities, repository,
   freshness and available capacity. A receipt is tied to one source.
   A slow upload must never keep its guest stopped.
4. Stop gracefully, disable autostart, fence networking and take the complete
   shutdown snapshot set, including unprotected data. The shutdown set
   includes writes since the earlier capture. Recheck identities and retain
   the previous image. Rebuild in place and run offline application,
   migration and persistence checks. Journal the network release before it
   can happen. Only verified isolated trials may undo private writes.
5. Verify online health and enqueue the post-upgrade backup through the same
   capture writer. Overlap that backup with other guests' work. Keep rollback
   assets until retention conditions are met. Do not advance the next version
   step before its predecessor is protected. Report serving and protected
   separately. Never revert possible client writes automatically.
6. Stage host closures concurrently. Activation and reboot require an
   exclusive host barrier. Drain work, inspect unresolved operations, check
   guest recovery coverage and retain the last bootable generation. Require
   boot and service health before accepting another operation. Keep a
   console recovery path. Never run the installer from this loop.

### Why two snapshot points?

A local snapshot protects against a bad migration while the pool survives.
It disappears with the pool. A verified offsite pair covers host loss up to
capture time. Keeping the guest online during transfer avoids introducing
upload latency into downtime. A second, local snapshot at shutdown closes
the local rollback gap. The offsite recovery point can still predate the
last acknowledged write. Zero loss on pool failure needs a separate durability
design or a write freeze through final offsite verification.

A detached root can be prepared before verification. An optional rehearsal
can use independent disposable clones with no NIC, shared mounts, external
side effects or live volume ownership. Never promote that clone after the
source has resumed accepting writes. It is stale. Start with image prefetch
and the ordinary in-place rebuild. Add clone rehearsals only for measured
migration risk. Making a shutdown snapshot the sole prerequisite for live
root replacement would change the recovery guarantee and current policy.

### Rust boundaries

Use concrete private constructors for approved plans, checked recovery
receipts and fenced trials. Consume them by value. Bind a cutover permit to
the live lock guard with a lifetime and keep raw Incus mutation functions
private. Own worker lifetimes with scoped threads and bound work queues.
One journal owner commits results. Workers send evidence, never a bare
success flag. Keep the capture path able to drain while workers wait for
I/O. Avoid holding a repository slot while waiting for another queue.

Rust cannot prove that a server still grants access, a disk is the same, or
an earlier process did not publish the network. Persist intent before effects,
sync completion after inspection and reconstruct permissions from fresh
evidence after restart. A panic, timeout, partial restore or unknown outcome
leaves an incident. Block backup and maintenance until the operator inspects
and explicitly resolves the operation ID. Never clear a marker on Drop.

## Capacity and failure review

| Failure | Required outcome |
| --- | --- |
| One repository is slow | Schedule ready independent work. Keep the affected service online and delay its rotation. |
| Upload fails or old image cannot be verified | Preserve capture evidence. Retry backup within policy. No cutover. |
| Pool lost during upload | Recover from the last verified offsite pair. Declare the potential loss since its capture. |
| Host returns after replacement | Keep it fenced. Revoke old credentials and prove denial before authorizing a successor. |
| GitHub, Kafka or provisioning storage unavailable | Keep serving and continue already authorized protection where permitted. Defer new grants and mutations that need fresh authority. |
| Withdrawal, missing assignment or drift | Block affected actions, preserve data and review. Never infer deletion. |
| Failure after network release | Preserve newer writes. Use explicit paired restore to separate volumes. |
| Signing workflow reset or missing checkpoint | Require independent recovery of the generation floor. Never silently start at zero. |

One repository and one active writer per deployment. The existing
[per-instance worker limits](backup-instances.md#parallel-operations) apply
per host and command. Allocate static per-host connection budgets whose sum,
including verification, maintenance and emergency reserves, fits the account.
Enforce one shared local limit across commands. Validate the fleet sum before
publication. Avoid a distributed lock service. A move requires revocation,
fencing and an exclusive handoff even if the old machine appears dead.

## Rehearsal and adoption

The [test executor](../tests/provisioning/src/distribution/agent/executor.rs)
adds failure injection to the [local rehearsal](host-reconciliation.md).
It revalidates the plan under a fixture lock, rejects stale decisions and
repeat attempts, and leaves a pending marker on interruption. The fixture
has one reservation and a pinned reference image. A new run creates a new
synthetic installation. It cannot resolve an earlier incident.

The opt-in Linux mode requires the restricted lab-test remote, Incus CLI,
Borg 1.x and the reference image already imported into test. Verify the
endpoint, enrolled test project, free capacity and unused names first. Build
reference-container-metadata and reference-container-image sequentially.
Set INCUS_TEST_METADATA and INCUS_TEST_ROOTFS to the respective tar files.
The combined fingerprint must match the reviewed fixture pin.

```sh
nix run --max-jobs 1 --cores 1 path:.#provision-demo -- --lifecycle-test
```

This creates real test resources. Record the printed prefix and private
temporary directory. Inspect the project, names, attachments and journals
on success or failure. Stop and remove only matching disposable instances,
snapshot and unused custom volumes. Remove the image only if imported for
this run and still unused. Remove the private local fixture after inspection.
The command deliberately retains evidence and does not clean up remotely.

The fixture stages a stopped second root concurrently with local Borg work.
It verifies the archived split image by fingerprint and restores a separate
volume onto the matching already imported image. An opaque consumed Rust
value gates the restore method. It checks the original and recovered HTTP
payloads without a NIC. This proves neither production authority nor remote
durability. The reservation and escrow are synthetic. The test uses a local
directory lock and a fresh local repository. It never exercises production
root rotation, host reboot, a real release change or VirtioFS.

Before rollout, integrate with the existing Rust runner in a disposable
host, test two deployments with one delayed upload, inject power loss at
each journal boundary, and verify failed migrations and post-release writes.
Measure per-guest unavailability, capture age, queue delay, peak space,
connection use and total window duration against the current runner. Test
host replacement from escrow with the old owner fenced and Kafka down.
Keep production VM coverage until the current contract is explicitly retired.
