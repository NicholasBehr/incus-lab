# Deploy from one terminal

The workstation uses the [backup profile](backup-console.md) and Tailscale SSH
as admin. Install the matching host release and use a private terminal.
After configuring the profile, run these commands from the checkout.

```sh
deploy() { nix run path:.#deploy -- "$@"; }
deploy status
deploy images
deploy upgrade --all --plan
```

The host has its own `deploy` executable. It runs Incus locally under sudo.
Routine inspection and rotation work from either terminal. Keep the 1Password
session, SSH agent, receipt signer and storage administrator on the workstation.
The host receives the operator's normal sudo input. No agent forwarding,
Incus API token, new tailnet grant or passwordless sudo rule is needed.

## Release selection and creation

`deploy sync` runs the host's existing release importer. For an explicit
Actions run use `deploy import RUN_ID KIND`. Inspect `deploy images KIND --json`
for full fingerprints and revisions. Automatic upgrades use only retained
releases marked verified by the importer for this repository. A missing version
or conflicting release requires inspection. Explicit rotations can also use
older pinned service images that pass host provenance and contract checks.

Run `deploy create` on the workstation for guided selection. An instance can
have a different name from its service kind. For example, to provision a
second Paperless instance, review and apply the following commands.

```sh
deploy create paperless-two paperless-latest --plan
deploy create paperless-two paperless-latest
```

An omitted image defaults to NAME-latest. Use a full fingerprint to keep a
target fixed between invocations. Review the volumes, resource limits, image,
backup contract and service identity before approving escrow. Each instance
gets its own repository and shares the service's deployment contract.
Use `backup enroll NAME` for an existing instance.

The workstation guides signed enrollment, provisioning, health checks and a
first verified backup. When credential setup is pending, stay in the same
terminal or return with `deploy setup NAME`. Use `deploy status NAME --details`
to inspect protection and guest readiness. `deploy resume NAME` on the
workstation also handles pending escrow. On the host it handles later stages.
Use `deploy cancel-reservation NAME --plan` to review cancellation of an unused reservation.
Cancellation is separate from removing a provisioned service.

## Credential setup

The host checks the pinned guest health commands and the instance identity.
Setup uses the guest's declared enrollment list. It offers missing credentials
individually, starting with Tailscale, and supports `deploy setup NAME CREDENTIAL`.
Use a private interactive terminal for device authorization. Guest web
accounts, third-party approvals, hardware pairing and issuance of restricted
Incus test tokens remain operator actions. Follow the
[service-specific guides](deployment.md#build-import-and-create).

- For Immich, create the first administrator **before** enabling Tailscale.
  On the workstation run `deploy setup NAME --admin`. Supply the email and a
  1Password reference such as `op://Vault/Item/password` at the prompts.
  Only use a dedicated new password. The workstation encrypts it to an
  ephemeral host key. The host decrypts in memory and sends the signup
  request through stdin to the guest's loopback API. This trusts the host
  and guest with that application password. It never sends vault access.
  If signup is interrupted, check the account before trying again.
- Paperless, Nextcloud and Home Assistant offer their interactive account
  tools. Skip creation for existing accounts. T3 uses the guest's own
  device login and restricted Incus enrollment flows.
- Approve a fresh backup after enrollment. A deferred capture can be run
  with `deploy resume NAME`. Check `deploy health NAME` for the release's
  application checks. Service-specific external checks still apply.

## Upgrades and explicit rotation

```sh
deploy upgrade paperless --plan
deploy rotate paperless paperless-latest --plan
deploy upgrade --all --detach
deploy jobs
deploy follow JOB
```

Upgrade selects a newer semantic version of the same service kind. Rotate
takes an explicit image and can rebuild the current release. Check release
compatibility before choosing an older image. For a paired data rollback
use the recovery procedure below. Plans show the current and target roots,
resource and storage changes and any backup policy change. Applying a plan
asks again before scheduling any downtime.

The host runs the approved batch sequentially in systemd. The worker checks
the plan digest before the fresh safety backup. The existing lifecycle
supervisor validates the recovery point and checks the plan again under lock.
A changed plan, failed check or incomplete guest setup stops the batch.
Inspect the affected service before submitting a new plan. Closing the
terminal stops following a job. Each CLI lists and follows only its own jobs for the current boot. Deployment jobs cannot be cancelled mid-rotation.

## Rollback, retirement and recovery

Use `deploy rollback NAME --list` to inspect local recovery pairs.
Run `deploy rollback NAME POINT --plan` and then repeat without the flag.
The host requires explicit data-loss approval and retains newer writes on
separate volumes. Check the guest and run `deploy resume NAME` after recovery.
Use [paired recovery](deployment.md#paired-recovery) for retention details.

On the workstation, review `deploy remove NAME --plan` before `deploy remove NAME`.
With multiple histories specify `--id SERVICE_ID` on the removal command.
Confirm the exact deletion inventory. The host verifies a final stopped
backup, removes owned local resources and retires the binding. The workstation
then reviews writer removal, verifies denial and signs revocation evidence.
Preserve the vault, receipts and off-host archives. After an interruption
inspect the actual state. If already retired, use `backup revoke-writer SERVICE_ID`
to finish revocation. Never repeat deletion as a revocation retry.

For a lost host use `backup recover-host --plan` and `backup recover-host` on the
workstation. Follow the [host-loss procedure](backup-host-recovery.md),
including fencing and old writer revocation. Stay connected for interactive
operations. A failed locked operation blocks further changes. Follow the
[reconciliation procedure](deployment.md#rotate-the-root) before resolving
the exact operation ID.
