# Moving production backups to per-instance Borg repositories

**Supervised cutover.** The production configuration enables per-instance
capture, local health checks, remote catalog checks and monthly verification.
Pruning stays off. For a new pilot, set `perInstance.scheduling.enable = false`
before activation. Use the shared configuration at `607096a` for
the final baseline and rollback. Merging the change does not switch the host.

The [public trust block](../modules/nixos/incus-host/backup-trust.nix) pins the
destination, provider keys, vault and receipt signer. The workstation wizard
saves the full profile in the administrator vault. For an existing profile,
run `backup-admin profile escrow` to create or verify that copy. It also identifies
the maintenance item, administrator public key and Tailscale destination.
Preserve independent recovery access to 1Password.

This release adds signed removal approval, SSH writer
rotation, portable audit evidence, guarded manual compaction and cutover
checks. It keeps Borg 1.4.5. There is no shared-history import. Each instance
has its own deduplication boundary and service ID, even when two instances
use the same deployment contract.

## Before scheduling a change

- Record an owner, a maximum interval in seconds between captures for each
  service, a rollback deadline, a retention period for the old history and
  a minimum free-space reserve. Account for the old copy, new full uploads,
  lost cross-service deduplication, immutable images, local snapshots,
  interrupted runs and unreclaimed segments. Measure a representative upload
  before deciding whether the fleet fits the deadline. If it cannot fit,
  stay on the shared writer. The modes are mutually exclusive.
- Pin the old and new host releases, source revisions, deployment contracts,
  Borg binaries and recovery instructions. Demonstrate a restore from the
  old repository. Check access independently of the host. Keep the old
  journal and repository readable for the agreed recovery window.
- Prepare [signed enrollment](backup-signed-enrollment.md). Verify provider
  restrictions and SSH pins, independent access to the vault, receipt signer
  and administrator agent, and an off-host evidence destination with a
  separately recorded digest. Rehearse [blank-host recovery](backup-host-recovery.md).
  Validate the actual workstation build and provider account before use.
- Configure [failure and heartbeat monitoring](backup-instances.md#routine-operation).
  Confirm a failed job reaches the operator and that a missing heartbeat
  triggers an external alarm. Agree who will fence an old host or revoke a
  writer. A green local status alone cannot detect a dead host.

## Controlled switch

1. Freeze deployments and drain timers and running jobs. Resolve pending
   captures and lifecycle markers with their owning release. With the
   shared configuration and new CLI, run a final `sudo backup-guests run`,
   `sudo backup-guests verify --wait` and `sudo backup-guests migration baseline`.
   Save the UTC times, repository and archive IDs independently. The baseline
   matches live UUID and volumes to a completed journal and checks catalog
   presence. It does not restore data.
2. Apply the [staged configuration](backup-instances.md#controlled-onboarding)
   with signed enrollment, automatic scheduling and pruning off. Open a fresh
   admin session and run `nix run path:.#backup -- check-profile` on
   the workstation before starting enrollment. Leave
   incremental root rotation off. Start with one low-impact service.
   Run `nix run path:.#backup -- enroll NAME --plan`, then repeat without
   `--plan` in the [same terminal](backup-console.md). Confirm the first
   full pair and escrow readback. Run `sudo backup-guests migration status NAME`.
3. Test an isolated restore of that pair with networking fenced. Confirm
   both mounts, ownership, application data and image fingerprint. Check
   `sudo backup-guests doctor NAME` and independently review and export the
   [signed inventory](backup-maintenance.md). Record the time remaining for
   every other service. Return to the shared configuration before the
   deadline if the pilot cannot finish in time.
4. After a later declared window starts, run
   `sudo backup-guests dispatch WINDOW` under supervision. Dispatch is
   fleet-wide and can report uncovered peers during the pilot. Inspect each
   result. For a manual-only service, run a second `sudo backup-guests run NAME`.
   Run `sudo backup-guests migration check MAX_GAP_SECONDS NAME`.
   Supply the approved integer limit. The gap is the interval between
   the latest shared capture and the first signed capture, rounded up to
   seconds. It excludes upload completion time. Independently check when
   the point became recoverable. The check also requires a later retained
   point in a configured window or a second manual point.
5. Repeat in bounded batches. Before any pruning, run the check without
   NAME for a common fleet limit, or record every per-service check for
   differing limits. Reconcile the complete fleet with `migration status`.
   Enable scheduling with verification on and pruning off. Observe the
   first unattended cycle, health, remote doctor, actual alert delivery,
   throughput, guest stop durations and free space. Record operator sign-off.
   Enable logical retention separately after preview and signed approval.
   Leave physical reclaim manual and gated on provider acceptance.

## Stop and rollback

If a check fails, pause scheduling and deployment. Preserve both histories,
journals, pins, escrow items, signed evidence and snapshots. Reconcile active
operations before switching writers. Restore the pinned shared configuration
only if it can still protect the running deployments. Take a fresh shared
batch, repeat baseline and verification, confirm old archive IDs remain
readable and restore safe scheduling. Keep the new repositories for recovery.
Revoke unused writers through the administrator after confirming their exact
identities. If incompatible, repair forward under incident supervision.
Reverting backup configuration never authorizes rolling back live data.
A later attempt needs fresh signed points after the newest shared capture.
