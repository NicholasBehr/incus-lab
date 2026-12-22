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

Run `backup init` once if there is no profile. For a replacement workstation,
restore the reviewed profile from the vault and verify its pins independently.
The default is `~/.config/backup-admin/profile.json`. To select a different
profile use `backup --profile FILE COMMAND ...`. The host installs its own
`backup` executable. Never copy the workstation profile, agent or vault
credentials onto the host to run it.

## Choosing the command

| Task | Command |
| --- | --- |
| Create, change or retire a service | `deploy create`, `upgrade`, `rotate` or `remove` |
| Connect backups to a running deployment | `backup enroll` |
| Enroll application credentials | `deploy setup` |
| Check current and available releases or application readiness | `deploy status` or `deploy health` |
| Review local protection, check policy deadlines, check remote pairs | `backup status`, `backup health`, `backup doctor` respectively |
| List captures on the host or independently compare escrow and provider history | `backup history` or workstation `backup inventory` |
| Check retained snapshot contents or read repository data | `backup verify NAME --compare` or `backup verify NAME` |
| Change the instance root or replace a repository writer | `deploy rotate` or `backup rotate-writer` |
| Revert to a local paired snapshot, recover a Borg archive, rebuild a lost host | `deploy rollback`, `backup restore`, `backup recover-host` respectively |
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
backup verify paperless --compare
backup verify paperless --detach
backup doctor paperless
backup prune paperless --plan
```

Run and verify follow by default. Closing the terminal ends observation.
Job IDs and results last for the current boot. The recovery journal survives
reboot. Use `backup cancel JOB` to stop verification or prevent further fresh
captures in a running batch. A captured service finishes its upload and
pending journal recovery can still run. Check the final outcome with
`backup follow JOB`. Comparison hashes the latest retained snapshots against
authenticated metadata. Plain verify reads the encrypted repository data.
Prune uses the host's interactive preview and signed removal policy.

## Workstation administration

- `backup inventory` and `backup inventory --details` independently inspect
  escrow and repository metadata. Use a full service ID when a name has
  multiple histories. `backup audit NAME` records holds, approved removals
  and recovery evidence. Keep the resulting digest independently.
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
