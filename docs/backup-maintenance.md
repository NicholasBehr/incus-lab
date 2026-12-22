# Independent maintenance pilot

Use the [single-terminal backup CLI](backup-console.md) for the workstation-led flow.
The separate commands below also support manual operation and diagnosis.

Use a trusted workstation with the [enrollment profile](backup-signed-enrollment.md),
both approved agent identities, the signed enrollment receipt and interactive
access to the administrator vault. Run the host commands in a separate checked
admin session. The host never receives a maintenance key or vault token.

**Do not compact production storage until provider acceptance.** The manual
command can destroy recoverable segments. No timer calls it. The host enforces
signed approvals for logical removals in signed mode. A compromised host
could still issue direct Borg commands. Use server-side append-only access,
independent inventories and an external rollback copy.

## Inspect before locking

On the workstation, run these from the reviewed checkout.

```sh
nix run path:.#backup-admin -- status PROFILE.json
nix run path:.#backup-admin -- maintenance --plan PROFILE.json SERVICE_ID
```

Omit SERVICE_ID to choose a service by number for planning, audit or revocation. Compare the repository suffix in both terminals because menu order may differ. Explicit IDs remain supported. Status compares escrow and local enrollment receipts,
repository and archive IDs, image pairs, transaction history and writer access.
It fetches manifests and image records, which can take many SSH round trips.
It does not read every payload. The plan shows exact archive IDs, expected
removals from the previous review, missing entries and any recorded holds.
Missing baseline, unavailable service or drift returns nonzero. Neither
command advances the baseline. Missing workstation receipts require recovery
of the independent records. Vault-only inventory remains available via
[recover-host](backup-host-recovery.md).

For initial review, reconcile every archive with independent recovery evidence.
For subsequent reviews, compare the previous digest with your separately
preserved copy. Preserve the repository and suspend pruning on unexplained
loss, replacement, access drift or suspected compromise. Never clear evidence
to establish a new baseline. New writer generations require independent
reconciliation before continuing an existing chain.

## Record an observation

The workstation command `backup audit NAME` opens a preview before taking
the host lifecycle lock. Only a confirmed review proceeds to revalidation
and signing under exclusion. Escrow to 1Password follows host release. Use
the [console evidence instructions](backup-console.md#workstation-administration)
to backfill existing records or recover on a new workstation. The separate
two-terminal workflow below holds the lock throughout and leaves evidence
export to the operator.

For a guided two-terminal review, run the host command below first, then use
`nix run path:.#backup-admin -- audit PROFILE.json --interactive`. Choose
the service and match the host code. Select numbered points and images by
UTC time and ID. Enter keeps existing holds and approves no new removals.
Releasing a hold needs separate confirmation. Supply verified UTC dates and
whole GiB for capacity. Blank capacity blocks compaction.

Alternatively prepare a local review file. This conservative example approves no removals and
records unknown capacity and recovery dates.

```json
{"remove":[],"hold":[],"drill":0,"full_check":0,"free_bytes":0,"reserve_bytes":0}
```

- Use full archive IDs from the independent plan. Compare the exact proposed
  changes against `sudo backup-guests prune NAME --plan` **before** pruning.
  The per-instance prune path retains images and checkpoints. Ensure pending points, verification
  baselines and rollback pairs are retained. If necessary suspend pruning
  until conflicts are resolved. Only previously recorded IDs may disappear.
  A review neither performs pruning nor changes the deployment policy.
- Enter UTC Unix seconds for the last successful isolated drill and full
  verification. Use observed available bytes and an operator-reviewed reserve
  for backups, snapshots, recovery and compaction. These values are operator
  attestations. The pilot has no automated quota forecast.
- Review monthly. Warnings include a 40-day full-check age, a 90-day drill
  age, insufficient reserve and a conservative 30-day grace period starting
  when a removal is first observed. These are pilot review thresholds.

Run on the host during a quiet period. This holds the fleet lifecycle lock.
Resolve pending backups before starting.

```sh
sudo backup-guests maintenance audit SERVICE_ID
```

On the workstation run the matching operation.

```sh
nix run path:.#backup-admin -- audit PROFILE.json SERVICE_ID REVIEW.json
```

Compare the code through the trusted host terminal. Review the service,
repository, inventory and holds before approving the named review with `y`.
The workstation checks inventory again, saves a signed record and signs a
release bound to the fresh host challenge. Confirm release on the host.

Preserve `~/.local/state/backup-admin/HOST/SERVICE_ID/receipt.json`, replacement
receipts, all numbered audit records and the latest digest in independently
recoverable protected storage. Export after each accepted review to a new
directory on independently protected storage. Import into an empty workstation
state using the independently recorded digest.

```sh
nix run path:.#backup-admin -- evidence export PROFILE.json SERVICE_ID DIRECTORY
nix run path:.#backup-admin -- evidence import PROFILE.json SERVICE_ID DIRECTORY
```

This copies the current receipt and numbered audit chain. Preserve older
receipts separately, particularly across a rotation. The tool verifies
signatures and readback. It cannot establish the physical independence or
immutability of the destination. The signature chain detects
edits and interior gaps. An independent latest digest is necessary to detect
truncation or loss of the whole directory. Keep a copy of the reviewed public
profile. None of these records contain the Borg passphrase or SSH private key.

## Retired writers

Before removing access, inspect the exact forced-command line in the plan.
After final capture and retirement, remove only that line via the provider.
Keep unrelated authorizations and the maintenance login intact. Then run
`sudo backup-guests maintenance revoked SERVICE_ID` on the host and
`nix run path:.#backup-admin -- revoked PROFILE.json SERVICE_ID REVIEW.json`
on the workstation. The host requires explicit authentication denial on
both pinned ports. The workstation checks the authorization file and the
independent repository inventory. Connection failures cannot prove revocation.
Retain the retired record. This command does not erase credentials or history.

## Interruption and rehearsal

Interrupted checks leave the host's durable lifecycle marker. Check the marker,
workstation evidence and provider activity. Confirm the process has stopped
and reconcile the inventory. Only then use the exact operation ID with
`sudo backup-guests resolve-lifecycle OPERATION_ID`. A timeout alone never
releases exclusion. The signed receipt on the host acknowledges a digest.
It cannot substitute for independent evidence.

Run `nix run path:.#backup-admin -- compact --rehearse` without a provider or
vault. Approve compaction of the temporary fixture. The test creates an encrypted
local repository, retains its original segment boundary and index, simulates
logical loss, recovers deleted bytes on an isolated copy, exercises simulated
grace expiry and checks the approved inventory before local compaction.
It verifies data and both surviving IDs afterward. The temporary directory
is discarded on normal exit. This drill accepts no target path or URL.

## Apply reviewed retention

Run `sudo backup-guests prune NAME --plan`. Match every proposed full ID
against the independent plan. Do not approve unrelated images. Sign only intended removals.
A signed audit permits a subset of those IDs for 31 days. A hold blocks the
affected proposal as a whole. Unapproved removals, conflicting holds, a
changed deployment or a changed preview stop application. An adopted unsigned
writer must complete enrollment before pruning under signed configuration.
Signed retired histories cannot be removed through the host CLI.

Run `sudo backup-guests prune NAME` and audit again immediately with no
outstanding approvals. Record the latest digest off host. The deletion grace
starts when the independent audit observes the disappearance, even if Borg
pruned earlier. Continue regular audits during the grace period.

## Replace a host writer

Save the current evidence first. Inspect `sudo backup-guests rotate-writer NAME --plan`
and then run it without `--plan`. Replace exactly the old provider entry
with the displayed restricted entry. Keep other authorizations intact.
Confirm the old identity is denied on both ports. When prompted, run
`nix run path:.#backup-admin -- rotate-writer PROFILE.json SERVICE_ID`
on the workstation and compare the code over the trusted host session.
Check the repository and recovery pair, then run doctor and sign a new
audit. Verify the original receipt before accepting continuity of the
audit chain. Export the new evidence. On interruption, reconcile the marker
and pending generation before resuming. Never create a second repository
to clear a failed rotation.

This rotates the service's append-only SSH writer. Administrator, receipt
signer and Borg encryption key changes require separate custody procedures.
If a host leaked decryption material, fence it, preserve historical evidence
and establish fresh encryption in a new repository. Changing SSH access
alone cannot restore confidentiality.

## Supervised physical reclaim

After provider-specific rollback and interruption tests, schedule a quiet
period. The host excludes fleet lifecycle work for the entire operation.
Allow bandwidth and time for two complete reads. The host waits up to 24
hours for release. If both reads and compaction cannot comfortably fit,
keep reclaim off and provision additional capacity. Require independent recovery
of a pre-compaction copy and verify free space at the provider. The approval
cannot establish these facts automatically.

1. Require at least 30 days since the last observed deletion. Confirm no
   holds or pending removals, a successful drill within 90 days and a full
   check within 40 days. The latest audit must be within 31 days, active,
   and match the current inventory and writer transaction. Refresh the audit
   and export after any intervening backup.
2. On the host run `sudo backup-guests maintenance compact SERVICE_ID`.
   On the workstation run
   `nix run path:.#backup-admin -- compact PROFILE.json SERVICE_ID EVIDENCE_DIRECTORY`.
   Compare the code, current inventory, export and capacity. Confirm only
   when other writers are excluded and provider acceptance is documented.
3. The client checks all data, rechecks eligibility and verifies the exact
   manifest and repository under Borg's exclusive lock. It compacts with
   Borg 1.4.5, checks all surviving data, compares inventory and signs a new
   release. Export that record. If interrupted, assume compact may have
   committed. Preserve the rollback copy, check surviving data and reconcile
   both ends before resolving the host marker. Never retry blindly.
