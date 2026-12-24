# Backup from one terminal

Install the reviewed host release first. On a trusted workstation with Nix,
Tailscale, 1Password CLI and its SSH agent, run the following from the
matching checkout. The function works in Bash and Zsh.

```sh
backup() { nix run path:.#backup -- "$@"; }
backup --help
backup check-profile
backup enroll paperless --plan
backup enroll paperless
```

To make both consoles available across terminal sessions, run
`nix profile add path:.#backup` from the reviewed checkout instead of defining
the shell function. Reinstall from the matching checkout after host upgrades.

Run `backup init` once if there is no profile. For a replacement workstation,
restore the reviewed profile from the vault and verify its pins independently.
The default is `~/.config/backup-admin/profile.json`. To select a different
profile use `backup --profile FILE COMMAND ...`. The host installs its own
`backup` executable. Never copy the workstation profile, agent or vault
credentials onto the host to run it.

For operations that require the two administrative keys, the CLI checks the
current SSH agent first. If it does not list both keys, the CLI looks for a
user-owned 1Password agent socket on macOS or Linux that lists both. It
still requires both signature proofs. A refused signature ends the operation.
The selection applies only to the current command.

## Choosing the command

| Task | Command |
| --- | --- |
| Create, change or retire a service | `deploy create`, `upgrade` or `remove` |
| Connect backups to a running deployment | `backup enroll` |
| Enroll application credentials | `deploy setup` |
| Check current and available releases or application readiness | `deploy status` or `deploy health` |
| Review local protection, check policy deadlines, check remote pairs | `backup status`, `backup health`, `backup doctor` respectively |
| List captures on the host or independently compare escrow and provider history | `backup history` or workstation `backup inventory` |
| Check retained snapshot contents or read repository data | `backup verify NAME --compare` or `backup verify NAME` |
| Replace a repository writer | `backup rotate-writer` |
| Restore one root and its data from ZFS or Borg | `backup restore NAME` |
| Rebuild a lost host | `backup recover-host` |
| Stop a backup job or abandon an unused service reservation | `backup cancel JOB` or `deploy cancel-reservation NAME` |

Each command owns its own job list and follow operation. `backup deploy`,
`backup maintenance --plan` and `backup revoked` remain compatibility
spellings for existing operators. New procedures use the commands above.

## What happens during enrollment

1. The workstation requests an interactive Tailscale SSH session as admin
   and runs the host gateway with normal sudo authentication. The gateway
   checks the logical hostname and accepts only defined commands and arguments.
   The host confirms the guest, volumes, policy and destination. Check them
   before consenting to release encrypted recovery material.
2. The workstation checks the full challenge digest on that terminal against
   the separate unprivileged relay. It checks the trust block, service, writer,
   repository, expiry and any saved intent. This replaces copying a short code.
   Both connections depend on the same Tailscale identity. For stronger
   independent confirmation, use the [separate console](backup-signed-enrollment.md)
   procedure from a separately trusted host console.
3. Review the proposed restricted SSH rule. Stop other key editors first.
   The workstation uses pinned port 23, an SFTP lock directory, a staged file,
   a complete byte comparison before rename and a fresh administrator readback.
   It preserves unrelated lines and accepts an already correct rule. It refuses
   duplicate, conflicting and port 22 writer authorizations. External editors
   can bypass the lock in the short interval between comparison and rename.
   The server must allow SFTP staging and overwrite by rename. There is no
   truncate-in-place fallback. If interrupted, inspect the authorization file,
   administrator login and `.ssh/backup-console.lock` before removing stale
   staging files. Never restore an earlier file over unrelated changes.
4. The host checks server restrictions, the workstation checks transaction
   advance and verifies recovery using the escrow readback. After signed
   activation, approve a brief guest stop for the first capture. The first
   upload runs in systemd. Check `backup jobs` after disconnecting. Once the
   job finishes, repeat `backup enroll NAME` to confirm the recovery pair.
   Reuse the original reservation and local intent after a failed enrollment.
   Stop on identity drift. Preserve any installed writer for inspection.
5. For fresh enrollment, approval includes signing the first inventory.
   With matching releases, `backup enroll` reuses the host terminal for the first
   audit. No sudo password is stored. A separate signed challenge still binds
   the audit to the service ID. The workstation requires exactly one
   recovery point and its one root image, with no previous audit or adopted
   history. It approves no removals and records no drill or repository scrub.
   It saves the signed chain to 1Password after host exclusion ends. Keep the
   printed digest independently. If disconnected or adopting history, check
   `backup inventory NAME` and use `backup audit NAME` for a missing baseline.
   An existing signed chain is never automatically replaced.

For a new instance, use the [deployment console](deploy-console.md). Review
`deploy create NAME IMAGE --plan` and apply by omitting the flag. Resume with
`deploy resume NAME`.
This uses the host deployment contract, locks and verified image. Application
credential setup still happens inside the guest. Use the
[cutover checklist](backup-rollout.md) to activate scheduling separately.

## Routine operations

Use the same commands on the host or workstation. The workstation needs
Tailscale and the public profile for these commands. No vault unlock is needed.
The host owns Incus, snapshots, the Borg cache, locks and upload traffic.

```sh
backup status
backup history paperless --latest
backup run paperless --detach
backup jobs
backup follow JOB
backup follow JOB --log
backup jobs --json
backup follow JOB --json
backup verify paperless --compare
backup verify paperless --detach
backup doctor paperless
backup prune paperless --plan
```

Each `backup run NAME` captures fresh data unless a pending upload must
finish first. With incremental verification enabled, a signed instance can
reuse verified chunks from its matching journal and receipt. Missing evidence
falls back to a full read. Use `backup run NAME --full` for a full read of
the new point or `backup verify NAME` for the whole retained repository.
A `legacy` version identifies a checked image without a declared release.

Run and verify follow by default. Closing the terminal ends observation.
Resume with a unique prefix of at least six hexadecimal characters. The live
table refreshes once per second. During transfer, columns show decimal bytes
per second. Completed rows show totals. Counters measure Borg protocol
traffic in the instrumented phases, including framing. SSH overhead, setup
and metadata traffic outside those phases are excluded. A stale sample
loses its rate after 15 seconds. A minute without data on a live connection
shows a separate notice. Local hashing or deduplication can cause long quiet
periods. Percentages require a known total.

Shutdown, snapshot and restart timings measure separate host operations.
A running VM started less than two minutes ago, or with an unknown start
time, gets up to a minute to finish booting before capture. The guest agent
must report systemd running or degraded. A timeout leaves the guest running
without creating a pending capture. Other services can capture while it waits.
The optional readiness time starts after restart and ends when all health
commands from the deployed revision pass. Probes stop with archival or after
two minutes. An unconfirmed probe leaves readiness unknown. Inspect guest
health separately. This observation cannot change a backup decision.

Use `--log` for this boot's detailed console worker journal. On the host,
redirected follow prints the same table at phase changes and every 15
seconds, plus a final summary. The DONE column includes failed services
that finished. Check STATE for success. JSON jobs returns a schema 1
object with a jobs array. JSON follow emits one schema 1 job object per line
including the terminal outcome. Redirecting those commands remotely or
piping JSON from status, health, doctor, history (without `--verify`),
`deploy status` or `deploy images` uses
noninteractive sudo and requires existing permission. Otherwise use an
interactive terminal or run them directly on the host.

The host keeps up to 128 recent summaries shared by both tools across
reboots, including scheduled captures. Missing timings mean unavailable
measurements. The recovery journal remains authoritative. History and
status show host time, with UTC and full identifiers in details.
Use `backup cancel JOB` on a console job to stop verification or prevent further fresh
captures in a running batch. A captured service finishes its upload and
pending journal recovery can still run. Check the final outcome with
`backup follow JOB`. Comparison hashes the latest retained snapshots against
authenticated metadata. Plain verify reads the encrypted repository data.
Prune uses the host's interactive preview and signed removal policy.

## Workstation administration

- `backup inventory` and `backup inventory --details` independently inspect
  escrow and repository metadata. Use a full service ID when a name has
  multiple histories. `backup audit NAME` records holds, approved removals
  and recovery evidence. Review prompts precede the host lifecycle lock.
  The workstation checks access, transaction and archive IDs again under
  exclusion. Inventory integrity and compaction holds are separate. Unknown
  capacity or a missing drill blocks reclaim without invalidating a backup.
  Keep the resulting digest independently. When no deletion has been observed,
  inventory shows `nothing to reclaim`. Use `--details` for the recorded check,
  restore drill, free capacity, reserve and any deletion grace deadline.
- `backup inventory [NAME_OR_ID] --json` writes a schema 1 object with
  `services`, `missing_escrow` and `ok`. Authentication still requires an
  interactive terminal for stdin and stderr. Redirect stdout to save the
  report. A failed inspection can produce a partial report and a nonzero exit.
- With matching host and workstation versions, enter `host` to accept a
  repository check only if the reported date is trusted. The command offers
  this only for the exact current catalog. Enter `df` for available GiB only
  when the reported filesystem reflects the storage account quota. Otherwise
  supply a whole number from the provider or leave capacity unknown.
  A restore drill requires separate evidence. Use `0` to clear a mistaken date.
- After a signed console review, revocation or compaction, the workstation
  creates and reads back a versioned 1Password Document with signed records
  and writer receipts. Profiles, recovery fields and evidence Documents use
  indented JSON. Signatures and digests cover canonical data, so display
  formatting is independent of verification. Save a signed baseline with
  `backup evidence export ID --vault`. Use the same command to retry an
  uncertain write after checking the Document in 1Password. A missing pinned
  copy requires investigation. Keep an independent directory export if the
  vault is unavailable. On a fresh workstation use
  `backup evidence import ID --vault` and enter the separately saved latest
  audit digest. Import requires an absent service state directory.
- `backup rotate-writer NAME` replaces the exact old rule under exclusion,
  checks both ports deny the previous identity and verifies the new writer.
  Renew the audit. After retirement use `backup revoke-writer NAME` to remove the
  writer and attest to denial.
- Use `backup evidence export ID DIRECTORY` to an independent destination.
  Follow the [maintenance safeguards](backup-maintenance.md) before
  `backup compact NAME DIRECTORY`. This performs two full checks through
  the workstation. Stay connected. Interrupting maintenance or rotation
  leaves a lifecycle exclusion. Inspect the operation ID in
  `backup run --plan`, the provider, host and signed evidence. Resolve only
  the reconciled ID on the host with `sudo backup-guests resolve-lifecycle ID`.
- For [host loss](backup-host-recovery.md), independently verify the new
  host, fence the old one and revoke all lost writers. Inventory from the
  vault with `backup recover-host --plan`. Run `backup recover-host`, select
  one point per service, then review the import and restore plans separately.
  Confirm each restore explicitly. If deferred, use the exact
  `backup restore NAME ARCHIVE SERVICE_ID --plan` selection before applying it.

The original host and workstation commands remain available for diagnosis
and separate-console recovery. A failed remote command never authorizes
automatic release of an exclusion, rollback, credential replacement or a
second destructive operation.

## Reading timing and transfer details

`backup doctor` shows the next systemd dispatch in host time, including
randomized delay. The nominal window in `next_window` still determines
freshness. The optional `next_dispatch` field comes from the systemd queue.
If the queue cannot be read, check the timer on the host before assuming a
capture will run.

`backup jobs` includes scheduled runs and separate pre-upgrade and
post-upgrade captures. Use `backup history NAME --details` to match timings
and transfer totals to each archive. Old captures without measurements
show a dash. The Borg averages divide protocol bytes by the sum of sampled
Borg operation durations, including verification. They exclude guest
shutdown and rebuild time. A deployment can include several captures.
