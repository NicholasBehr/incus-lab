# Signed enrollment pilot

Use the [single-terminal backup CLI](backup-console.md) for the workstation-led flow.
The separate commands below also support manual operation and diagnosis.

The [host configuration](../hosts/incus-lab/default.nix) selects signed
enrollment with automatic scheduling paused. Use Borg 1.4.5 and a
dedicated Storage Box account with the tested /home layout. Complete the
[provider acceptance checks](backup-testing.md#hetzner-append-only-acceptance)
before relying on this mode.

## Administrator-only escrow

Create one private, administrator-only 1Password vault named `incus-lab`.
Pin its ID in both configurations below. Keep separate items for the Storage
Box account, maintenance SSH key, receipt signing key and recovery instructions.
Keep the reviewed public profile recoverable independently of the original
workstation. Enrollment creates one recovery item per full service ID.

Run the host wizard over Tailscale SSH as admin. Run `backup-admin` on
a trusted workstation with an interactive 1Password CLI session. Keep the
vault session and SSH agent on that workstation. Never forward either to
the host or provision a service account or Connect token. Scheduled backups
require no vault access. The existing checked SSH rule for admin suffices.
Keep root and T3 denied. The former `enroll --local` path has been removed.

Use separate Ed25519 identities for receipt signing and Storage Box
administration. The signed workflow accepts public keys only in its profile.
Use a dedicated short-lived agent with confirmation enabled by its owner.
The CLI requires a terminal, a verified 1Password public key and proof of
possession through the agent on every invocation. SSH agent policy and
lifetime cannot be inferred from the public key. Do not forward your general
agent, store administrative private keys on the host, or place vault tokens
in Nix, command arguments or service environments. End temporary access
when the operation finishes. No workstation registration is required.

On Premium or Enterprise, adding `"checkPeriod": "always"` to the existing
Tailscale SSH `check` rule requires a fresh check on every new matching
connection, including the workstation relay. The default is 12 hours.
This applies to every admin login covered by that rule. It cannot gate
commands inside an open connection or SSH from the host to the Storage Box.
Keep separate approval for the maintenance key in the SSH agent. One
enrollment can require several signatures. See the
[Tailscale policy reference](https://tailscale.com/docs/reference/syntax/policy-file#checkperiod).

## Configure public trust

Use exact public key type and base64 blob without a comment. Replace every
placeholder. Verify each storage key separately against
[Hetzner’s published fingerprints](https://docs.hetzner.com/storage/storage-box/general/).
The tested port 22 endpoint presented an RSA host key and port 23 used
Ed25519. The writer must never authenticate on port 22.

```nix
# Add to the existing per-instance pilot configuration.
services.incusBackup.perInstance.enrollment = {
  trust = {
    host = "incus-lab";
    storage = "USER@HOST";
    pin22 = "ssh-rsa PUBLIC_BLOB";
    pin23 = "ssh-ed25519 PUBLIC_BLOB";
    signer = "ssh-ed25519 SIGNING_PUBLIC_BLOB";
    vault = "REPLACE_WITH_VAULT_ID";
  };
  adoptExisting = [ ];
};
```

Use a reviewed local JSON profile. Copy the same trust object from the
host configuration. Select a trusted Tailscale destination independently.
Set `maintenanceItem` to the ID of the Storage Box SSH Key item in the
pinned vault. The app reads only its public key field and checks it against
`storageKey`. Review that pin independently before using the profile. An old
profile pointing to a generic note cannot pass this check. Preserve the
original escrow references when planning an item migration.

```json
{
  "hostAddress": "incus-lab",
  "trust": {
    "host": "incus-lab",
    "storage": "USER@HOST",
    "pin22": "ssh-rsa PUBLIC_BLOB",
    "pin23": "ssh-ed25519 PUBLIC_BLOB",
    "signer": "ssh-ed25519 SIGNING_PUBLIC_BLOB",
    "vault": "REPLACE_WITH_VAULT_ID"
  },
  "storageKey": "ssh-ed25519 MAINTENANCE_PUBLIC_BLOB",
  "maintenanceItem": "REPLACE_WITH_ITEM_ID"
}
```

Use a reviewed checkout and the [workstation package](backup-admin.md).
The native 1Password CLI must be authenticated to the selected vault.
Use a test vault for acceptance before enabling the pilot. Keep the
administrative recovery kit and both identity backups independently
recoverable. The [host trust block](../modules/nixos/incus-host/backup-trust.nix)
contains only the public subset of the workstation profile.

## Run the ceremony

1. Create the parent directory `borg` in the storage login. Keep its other
   entries intact. On the host run `sudo backup-guests enroll NAME` from a
   private terminal. Production creation also starts enrollment interactively.
   Review the exact recipient, vault and path. Approve enrollment only for the intended service.
2. In a private terminal on the workstation, run the following from the reviewed checkout.

   ```sh
   nix run path:.#backup-admin -- enroll PROFILE.json NAME
   ```

3. The workstation verifies the pinned 1Password public key and asks the
   SSH agent to prove possession of the storage and signing keys. Approve
   requests from the expected process. If the writer is missing, install
   the displayed restriction once on port 23. Preserve unrelated entries.
   The workstation checks the actual authorization file before release.
4. Compare the host, service, repository and vault with the host terminal.
   Approve the named action with `y` or cancel with Enter. The service ID
   identifies one deployment even after name reuse. Its first 12 hex
   characters distinguish repository paths. Neither value needs to be typed.
   The host and client independently validate
   identity, restrictions, inventory and the writer's transaction. A fresh
   repository gets one synthetic probe. The workstation verifies the saved
   recovery record by item ID, imports the key into a local copy made from
   the encrypted probe segments and extracts the expected bytes. Only the
   exact probe may be logically deleted. Normal recovery archives are excluded.
5. Wait for the host to confirm activation. A workstation receipt alone does
   not guarantee that the final host lock and binding checks succeeded. Run
   `sudo backup-guests run NAME` for the first verified production point
   if deployment did not already do so. Inspect status and history.

The host approves only the active named session. Its private local socket
accepts the admin UID. Tailscale SSH runs the relay
as admin. Framed messages have size, version and schema checks. OpenSSH
signatures cover purpose, request, challenge, public trust settings and
transaction evidence. The host encrypts the recovery material to a
one-time age recipient signed by the administrator. Only ciphertext crosses
the relay. A signed receipt is persisted before logical cleanup. An expired
challenge cannot approve a new operation. A previously accepted receipt is
durable evidence and does not expire with the interactive session.

## Creating and resuming a protected deployment

Preview with `sudo deploy-guest create prod NAME IMAGE --plan`. With signed
per-instance backups configured, repeat without `--plan` to reserve the
instance ID and immutable image before creating volumes. Follow the ceremony
above when the host asks. An unattended invocation can record a reservation
but cannot approve escrow. Inspect `sudo deploy-guest status prod NAME --json`
and continue with `sudo deploy-guest resume prod NAME`. This uses the reserved
fingerprint even if an alias moved. A lifecycle failure still requires
inspection and explicit resolution before retry. Never adopt partial
provisioning by name.

Create and rotate request a verified point after successful provisioning.
Complete application logins in the guest using `enroll-service status` and
`enroll-service enroll CREDENTIAL`. After changing credentials run
`sudo deploy-guest resume prod NAME` to take another verified point. The
protection status reports backup state, independent of application logins.
For a lost host or revoked writer, follow [host recovery](backup-host-recovery.md).

## Recovery and transition

- A pending enrollment is not a writer. Rerun the same commands after an
  interruption. Preserve the host credentials and operation files and the
  administrator's private `~/.local/state/backup-admin/HOST/SERVICE_ID`
  directory. It contains public intent, observed transaction, vault item
  reference and signed evidence. Back up these records independently.
  An ambiguous vault response requires inspection by the full service ID.
  Never create another item or repository to bypass a conflict.
- New authorizations expire after 30 minutes. An adoption permits up to
  24 hours for a normal full backup. If the host already recorded a valid
  receipt, it can finish exact probe cleanup or activation without another
  transfer. A signed binding fails closed on missing evidence or changed
  writer, storage, pins or signer. Plan a supervised recovery and new
  attestation before changing those credentials. Automatic signer rotation
  and reissuing completed receipts are outside this release.
- To migrate a **previously enrolled pilot** inventory, temporarily list
  only its reviewed full service IDs in `adoptExisting`. They retain existing
  writer access while being adopted. Use the exact same login, passphrase
  and writer. Re-run enrollment, approving the normal service interruption.
  Adoption requires a fresh full backup and verifies its manifest against
  the pinned identity. It never creates or deletes a probe in that history.
  A disposable local repokey-format repository exercises key import, then
  the client compares the encrypted key to the live export. Remove each
  exception immediately after success. Never list a new reservation.
- Manual repository completion and terminal recovery export are disabled
  in signed mode. Recover using the independently stored vault record.
  Do not enable enforcement until existing histories, old recovery tools,
  emergency access and rollback have been rehearsed.
- These observations demonstrate behavior at enrollment time. An authorized
  account owner can still change restrictions later. They do not protect
  against compromise of the independent verifier or provider. Maintain the
  separate recovery path and review unexpected deletions before compaction.

## Automation

For signed production deployments, use `deploy-guest create prod NAME IMAGE
--plan --json`, `deploy-guest create prod NAME IMAGE --json`,
`deploy-guest resume prod NAME --json` and `deploy-guest status prod [NAME]
--json`. JSON create and resume close standard input. They cannot approve
escrow. Requesting resume on a protected service takes a fresh backup and
can briefly stop the service. Use status for observation.

Schema 1 reports the phase and next action. Status lists services and returns
success when inspection works, even if a row is blocked. For JSON create and
resume, 0 means success, 1 failure, 2 invalid arguments, 3 pending workstation
or guest setup, and 4 an observed lifecycle block. The full service ID
identifies the reservation. A blocked lifecycle operation has its own ID.
Inspect the marker before resolving it. Never clear it automatically.
