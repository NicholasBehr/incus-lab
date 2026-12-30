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

`deploy sync` and the scheduled image sync use the same importer. For an explicit
Actions run use `deploy import RUN_ID KIND`. Inspect `deploy images KIND --json`
for full fingerprints and revisions. Automatic upgrades use only retained
releases marked verified by the importer for this repository. A missing version
or conflicting release requires inspection. Explicit rotations can also use
older pinned service images that pass host provenance and contract checks.

Automatic sync skips five releases with retired disk contracts. These are Radarr, Sonarr and Media Sync 0.1.0 at `8d7da62`
and Media Sync 1.0.0 at `3148dd1`, plus Media Library 1.0.0 at `666ad55`. The importer matches the full revision,
guest and version before cataloging. Other unsupported contracts still fail
validation. If an older host stops here, upgrade host tooling first and
rerun `deploy sync`. Keep the artifact cache and existing images.

`deploy status` flags a running or failed scheduled sync and reports
`image_sync` in JSON. Inspect `journalctl -u guest-image-sync.service` on
the host if a release is missing. Sync and import show downloaded ZIP
megabytes, measured MB/s and elapsed time. Transient GitHub API reads get
up to three attempts with one and two seconds of backoff. A later retry
can reuse a cached ZIP after SHA-256 verification. Authorization failures,
invalid releases and Incus publication failures require inspection.

Sync reads each eligible run and its artifact list once and fetches each
source revision once. It prepares batches of up to four downloads with
two verification slots. Each batch must fit in `/var/tmp` with room for
the ZIP, extracted files and 2 GiB left free. Smaller batches run when
space is tight. The separate 8 GiB artifact cache has one owner. If
another import owns it, let that operation finish before retrying.

The terminal displays one row per image during preparation. Scheduled runs
write plain progress lines to the journal. Ctrl-C requests cancellation,
terminates active GitHub downloads and stops new publications. Allow an
in-progress verification or catalog operation to finish. Rerun sync to
reconcile interrupted imports and reuse verified cached downloads.

Image sync checks for unresolved lifecycle operations and pending captures
before discovery. Preparation runs outside the lifecycle lock. A failed
verification prevents publication of the entire current batch. Once all
workers have exited, each publication checks again under the lock. It adds
retained images and updates catalog metadata without creating a guest
lifecycle marker. An import failure stops the batch. Inspect the failed run
before retrying `deploy sync`. An already imported image can be reused after
provenance checks. Only a verified alias update marks the artifact complete.
Existing lifecycle markers still require inspection and explicit resolution.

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

After a setup capture or `deploy resume NAME`, the host checks application
health and gives required credentials up to one minute to become ready
after restart. Only the read-only enrollment check repeats. The guest stays
running and the backup lock is released. Initial creation still prompts
immediately for missing credentials.

If setup remains unconfirmed after a verified capture, inspect
`deploy status NAME --details` and `enroll-service status` inside the guest.
If both show ready, the existing recovery point stands. Repeating
`deploy resume NAME` would take another backup. Use `deploy setup NAME`
for missing credentials and accept its capture prompt after changes.

For [Kafka](kafka.md#provision-the-broker) 5.0 or newer, `deploy setup kafka`
offers Tailscale and broker setup. Each publisher independently runs
`sudo enroll-service enroll kafka` in its host shell. On T3 use the same
command in the guest shell or `deploy setup NAME kafka` for initial setup.

The host checks the pinned guest health commands and the instance identity.
Setup uses the guest's declared enrollment list. It offers missing credentials
individually, starting with Tailscale, and supports `deploy setup NAME CREDENTIAL`.
Use a private interactive terminal for device authorization. Guest web
accounts, third-party approvals, hardware pairing and issuance of restricted
Incus test tokens remain operator actions. Follow the
[service-specific guides](deployment.md#build-import-and-create).

- For Jellyfin, accept [read-only Media Library pairing](jellyfin.md#pairing)
  during full setup after Tailscale enrollment. Repeat with `deploy setup jellyfin`.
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

## Upgrade a service

```sh
deploy upgrade paperless --plan
deploy upgrade paperless 2.1.0 --plan
deploy upgrade --all --detach
deploy jobs
deploy follow JOB
```

Omit the version for the newest verified release of the same service kind.
An explicit version must be newer than the installed release. Check available
versions with `deploy images KIND`. Each image must agree with the VERSION
file at its pinned Git revision.

When a migration needs a specific intermediate release, add e.g.
`upgrade_via = [ "1.9.0" "2.0.0" ];` to the target deployment.nix.
List required stops in increasing order below the target. The planner also
reads their prerequisites and skips versions already reached. Carry forward
any requirements that still apply to later targets. Import missing releases
before retrying. The planner does not infer migrations from version numbers.

### Scheduled guest upgrades

The installed deployment contract controls unattended changes. All instances
on the same service release use that contract. Omit `upgrade` or set
`upgrade.mode = "manual";` for operator approval on every change. To opt in,
declare scheduled backups and an upgrade scope in the guest's deployment file.

```nix
upgrade = {
  mode = "automatic";
  allow = "minor";
};
```

`patch` stays on the current major and minor. `minor` includes patch releases
within the installed major. Major releases always require manual review.
The first upgrade to a release declaring this policy also needs approval if
the installed release lacks it. Inspect `deploy upgrade NAME --plan` before
applying.

With host scheduling and `lab.incusHost.automaticGuests` enabled, a fresh
scheduled recovery point can authorize the first step for a running guest.
The planner selects the highest imported version in scope and checks the
entire route before rebuilding. Each step needs verified import evidence,
a GitHub attestation matching its pinned revision and an unchanged service
contract. Only the list of required intermediate releases may differ.
Resource drift, new volumes, changed health checks, permissions, backup or
upgrade policies all require operator review. A verified release with a
changed contract logs an approval request and skips the upgrade without
failing the backup window. Verification and execution errors still fail
the window. Each successful rebuild gets
a verified recovery point before another step can use it.

`deploy status` shows the installed scope under `UPGRADE_POLICY`. In
`AUTOMATIC`, `candidate` means the target has a matching attestation and is
within scope. The scheduled planner still checks prerequisites and live
state. `approval` means the available versions exceed the scope.
`unattested` warrants inspecting the image import. `AVAILABLE` always shows
the newest release, even when the automatic candidate is an older version.

### Manual upgrade review

Review the route, contract, volume and resource changes. CPU and memory
projections show configured project usage for each guest independently.
Check physical headroom separately. Confirm the reviewed plan to apply
explicit limits during the isolated upgrade. Root growth, volume moves between pools and quota changes
remain in effect after paired rollback. Root shrinkage requires a separate migration. The fleet preview
reports blocked services alongside eligible ones. Any blocker prevents
the entire batch from starting. Use a named plan to review one service
independently. A missing installed version requires operator inspection.

Budget for three interruptions per step. The two captures each stop the
guest briefly. The rebuild includes an isolated boot and normal restart.
An incremental candidate can reuse verified persistence chunks from a
matching signed backup. The live check can still require full readback.
Both root images receive full checks. Keep monthly repository verification
active to detect corruption in reused chunks. See
[rotation verification](backup-instances.md#opt-in-root-rotation).

Repeat without `--plan` and confirm.
The host stores the reviewed plan in the private systemd job directory.
Rust checks the instance UUID, current root and remaining releases before
each step. The first step must match the reviewed storage plan. Later steps
must start with the resources and volume layout of the preceding release.
Each step takes a fresh verified safety backup, applies the pinned root,
checks health and completes protection before continuing. Services run
sequentially. A failed step stops the batch. Inspect `deploy status NAME`
and reconcile any failed lifecycle operation before planning again from
the installed version. Closing the terminal stops following the systemd
job. Each console shows its own jobs. Use a unique prefix of six or more
hex digits with `deploy follow`. Use `--log` for the current boot’s journal
or `--json` for structured samples. Recent job summaries survive reboot.

The dashboard links the safety capture to its upgrade and shows the current
version step. Downtime adds the observed intervals from stop request to
normal restart, including isolated validation and brief backup stops.
Application warmup and client reconnect time can extend the interruption.
An open interval has no observed restart yet. The display reports transfer
and hashing separately. Estimates require a measured total in the current
phase. A quiet transfer can coincide with local work. During a host trial,
check `deploy host pending` for the operation holding the lifecycle lock.

### Writes during an upgrade

A verified backup proves what was on disk at capture time. The guest resumes
during upload and can accept more writes. After the next graceful shutdown,
the upgrader takes a separate local snapshot of every owned volume before
rebuilding. This snapshot includes committed writes up to shutdown. A loss
of the host can also destroy that snapshot.

The host disconnects the NIC, disables autostart and boots the new root
on the existing volumes. Failed offline validation restores the shutdown
snapshots in place and rebuilds the old root while still isolated. This
discards private trial changes. Inspect the journals and both mounts before
resolving a lifecycle incident. Never start a partially restored guest.
The failed fingerprint is skipped automatically. A manual retry after
correction can clear it. A later successful upgrade with a verified backup
can retire earlier unprotected shutdown snapshots.

The host restores networking only after isolated health passes. Once it
begins reconnecting, even a failed normal restart requires inspection.
Never roll back automatically after this point. Continuous monitoring
covers external reachability. See [offline upgrades](service-contract.md#offline-upgrades-and-recovery)
and [pool safeguards](incus.md#resource-budgets).

## Restore, retire or recover

Use `backup restore NAME --list` to see recovery points. Run
`backup restore NAME --plan` to preview a selection or `backup restore NAME`
to select and confirm it. An older release always comes with its matching
persistence. Local snapshots taken at shutdown can contain later writes
than the off-host safety backup. They remain separate choices.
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

## Release visibility

`deploy status` compares CURRENT (installed), AVAILABLE (verified and
imported) and GITHUB (latest discovered version by kind). A higher GITHUB
value can mean an import is pending or failed. Use `deploy status --details`
to see the last published host manifest and guest source run, then `deploy sync` to reconcile. The local
`/var/lib/incus-backup/releases.json` catalog is informational. A missing,
future-dated or 25-hour-old observation suppresses the GitHub version.
JSON includes `github`, `github_observed_at` (Unix seconds),
`github_run_id` and `github_stale`.

[Kafka release notifications](kafka.md#github-release-notifications) wake
the same GitHub scanner as the safety timer. The host listens on partition
zero and checkpoints locally after successful discovery and import. A burst
causes a single reconciliation per batch. A failed scan retries after a minute.
The timer runs at startup and daily around 02:00 host time, including
missed calendar runs. After a scheduled capture with eligible guests, an
older or missing catalog triggers a refresh before locked upgrade review.
A failed refresh defers that review. Host upgrade selection still checks
the exact main revision independently. A notification carries no version
selection, installation command or URL. Normal backup, policy and offline
health checks continue to apply.
