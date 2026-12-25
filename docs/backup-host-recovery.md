# Rebuild after losing an Incus host

Use the [single-terminal backup CLI](backup-console.md) for the workstation-led flow.
The separate commands below also support manual operation and diagnosis.

This is a pilot runbook. A host backup is outside the design. Recovery needs
an independent reviewed Git checkout with pinned revisions, the administrator
1Password vault and a surviving Storage Box. Never restore a host registry,
old writer key, journal, machine ID or Borg cache from an untrusted host.

## Prepare before an incident

- Keep a reviewed Git mirror or bundle with every required deployment revision
  and flake lock off the host. Test checkout and Nix evaluation on a clean
  workstation. Keep a bootable installer, console access and instructions for
  rebuilding the pools, profiles and host from reviewed configuration.
- Preserve the public profile described in [signed enrollment](backup-signed-enrollment.md),
  including independent host key pins, logical host name, receipt signer,
  maintenance key fingerprint and vault and item IDs. Keep independent access
  to the account, MFA recovery and 1Password Emergency Kit. Do not put private
  keys, passwords or vault exports in Git or the Nix store.
- Keep one administrator-only vault with the maintenance and signing identities
  and one recovery item per service ID. Rehearse from another workstation.
  Review a separate protected offline copy under your organization's recovery
  procedure. The CLI does not export the vault.
- Record restore ordering, dependencies on external storage and network
  identities. Back up external data separately. Host-local snapshots and the
  operator's workstation cache must be unnecessary.

## Rebuild incus-lab

1. From a clean trusted workstation, restore the 1Password account and SSH
   agent. Restore the [reviewed profile](backup-admin.md#workstation-setup)
   from `backup-admin-profile-incus-lab.json` to `~/.config/backup-admin/profile.json`.
   If only the earlier `backup-admin-profile.json` exists, independently
   verify its host and public trust settings before using it.
   Check the public keys, vault and Storage Box host pins against independent
   records. Use `backup recover-host --plan` to inspect the escrow and
   available pairs while the old host is offline. Compare the list with
   your independent service inventory. A service with no escrow may be
   absent from this report.
2. Fence the previous machine. Revoke obsolete Tailscale devices, GitHub
   tokens and repository writers. Confirm denial. Keep the Storage Box
   administrator key off the host. Keep the old host fenced even after
   restoring Kafka, since the restored broker can trust an older SCRAM verifier.
3. Follow the [installation guide](installation.md) to rebuild `incus-lab`.
   Verify the new machine ID at the console and check the Tailscale
   destination before authorizing any remote action. Retain the original
   logical hostname. Archive the former `profile.json.machine-id` separately.
   Follow [host setup](host-lifecycle.md#set-up-a-new-host) to pin the replacement.
4. Import the prior signed evidence per service with
   `backup evidence import SERVICE_ID --vault` using the independently
   preserved audit digests. Confirm external mounts and application
   dependencies. Keep Kafka clients disabled until the broker identity,
   DNS and Tailscale Serve are ready.
5. Run `backup recover-host` on the workstation. Select one paired recovery
   point per service. Review the credential imports, new restricted writers
   and each restore plan separately. Recover dependencies first. Verify
   guest identity, volume mounts and application health after each restore.
   After restoring [Kafka](kafka.md), run `sudo enroll-service enroll kafka` on the
   replacement host to issue a fresh publisher password and retire the other
   credential. The old host's password is outside guest backups. Check
   `sudo events doctor` and `sudo events status` on the replacement host.
6. Run a fresh verified backup, renew each signed inventory with
   `backup audit NAME` and preserve the new independent digest. Inspect the
   next scheduled point before resuming maintenance. Record any lost writes
   since the recovery point and restore external data separately.

## Separate-console recovery

Run `nix run path:.#backup-admin -- recover-host PROFILE.json` on the
trusted workstation. Omitting the path uses
`~/.config/backup-admin/profile.json`. Check the replacement address and
logical host. The logical host stays the same across machine replacement.

The menu lists UTC point times from archive names, newest first within
each identity. Pick one row per service, such as `1,3`. Reused names have
distinct repository suffixes. Select only one generation of a name.
Enter cancels. Unavailable repositories are reported separately.
The summary checks each selected manifest, paired image and archive ID.
Original size is Borg's logical persistence size, excluding the separately
retained root image. The tool prints host commands with the IDs filled in.

Fence the old machine, revoke its writers and start the host wizards before
approving the batch. Import is sequential. Compare the fresh host code
for each service on an independently verified console. A previous signed
local receipt lets the workstation check for the old writer in the provider
authorization file. Without one, verify revocation independently. If a
later import fails, check earlier imports on the host before retrying.
Import never starts an automatic volume restore.

## Inventory from a trusted workstation

Use a fresh checkout, an interactive 1Password session and the selected
agent identities. Verify provider pins independently. The first command
uses neither a host nor its writer. It checks escrow, repository ID and
encrypted key and lists archive candidates. It does not verify archive data.

```sh
nix run path:.#backup-admin -- recover-host --plan PROFILE.json
nix run path:.#backup-admin -- recover-host --plan PROFILE.json SERVICE_ID
```

For explicit single-point selection use the complete 32-hex service ID and the full archive name, including
the host and service prefix. A failed repository makes the inventory command
return nonzero. Select a single healthy ID to proceed. Avoid choosing by
name alone, especially after retirement or recreation.

## Import one identity

1. Fence the failed machine and revoke its old writer entries. Confirm denial
   independently. Preserve unrelated entries. If the previous host might be
   compromised, investigate rollback and deleted archives before writing.
   Suspend pruning and compaction. Do not run two copies of a service identity.
2. Bootstrap clean storage and the reviewed host configuration via console.
   Preserve the logical host name and source repository. Re-enroll host
   networking and verify the new Tailscale destination independently. Keep
   public ingress closed. Only the checked admin relay should be available.
   Enable signed per-instance enrollment with the original public trust.
   Ensure the pinned deployment revisions are present in the host checkout.
3. On the workstation select one point. This checks both authenticated
   manifests, including revision and image provenance. It requires the
   existing encrypted repository to be accessible. Missing repository keys,
   unavailable Git history or damaged manifests require separate repair.
   Never initialize a replacement repository at the original path.

   ```sh
   nix run path:.#backup-admin -- recover-host PROFILE.json SERVICE_ID ARCHIVE
   ```

4. On the host run the displayed command. Use a private terminal.

   ```sh
   sudo backup-guests recover-host NAME SERVICE_ID REPOSITORY_ID
   ```

   Compare both identities, approve the named recovery and continue on
   the workstation. Install exactly the displayed restricted writer rule on
   port 23. Transfer the verification code from the trusted host console to
   the workstation. The session releases only this repository's passphrase
   to an ephemeral encrypted recipient. It checks restrictions, writes one
   small probe, observes its transaction and removes the matching probe
   logically. No maintenance key or vault session passes to the host.
   For interruption repeat the same import with the same IDs. Check the
   host acknowledgement before restoring. If a lifecycle marker remains,
   inspect the exact operation before explicitly resolving it.

## Restore and resume

```sh
sudo backup-guests restore prod NAME ARCHIVE --service-id SERVICE_ID --plan
sudo backup-guests restore prod NAME ARCHIVE --service-id SERVICE_ID
sudo deploy-guest status prod NAME --json
sudo backup-guests history NAME --latest --details
```

Review the exact recovery point, expected data loss, image and volumes.
An imported record is inactive until supervised restore binds the new
Incus UUID and storage. A same-name live service blocks recovery of an older
identity. For a live service restore, keep the safety backup and fenced old
root until the new service is validated. Follow [restore safeguards](restore.md)
for external dependencies and unsupported layouts. Check application health,
ownership, ACLs, network identity and the mandatory post-restore backup.
If only the last backup failed, inspect the journal and run
`sudo deploy-guest resume prod NAME` after fixing the cause. Do not repeat
a destructive restore to retry a backup.

Repeat in dependency order. Verify a scheduled backup with the workstation
offline and restore a changed sentinel before resuming maintenance. Record
the [complete host loss drill](backup-admin-plan.md#complete-host-loss-acceptance-test)
separately from protocol tests.
