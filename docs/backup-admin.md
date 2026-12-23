# Backup administration

Use the [single-terminal backup CLI](backup-console.md) for the workstation-led flow.
The separate commands below also support manual operation and diagnosis.

A trusted workstation needs Nix with flakes, a reviewed checkout and the
credentials for the task. No workstation registration is required. The CLI
does not track the workstation identity. Keep administrative keys away from
the Incus host. Review the selected revision before letting any program use
the SSH agent or vault.

| Target | Validation so far |
| --- | --- |
| x86_64-linux | Native package checks and disposable guest run |
| aarch64-linux | Nix derivation evaluated only |
| aarch64-darwin | Native build and Borg recovery with a real 1Password test vault passed |
| x86_64-darwin | No output. The pinned Nixpkgs dropped this target and the earlier package set supplies Borg 1.4.4. |

See [signed enrollment](backup-signed-enrollment.md) for the opt-in
host wizard and interactive admin client. Run the client on the trusted
workstation with the administrator-only `incus-lab` vault. Keep 1Password
and the SSH agent off the host. No maintenance private key path is accepted by the
enrollment command. The [manual pilot](backup-instances.md) remains available
on deployments without signed enrollment configured.

Use `recover-host PROFILE.json` to select recovery points by service and UTC
time. Review the replacement host, sizes and images before approving credential
import. Use `recover-host --plan PROFILE.json` for inventory only.
See [host recovery](backup-host-recovery.md) for the host verification step.
Always use a separate test vault for rehearsals.

See [independent maintenance](backup-maintenance.md) for inventory review,
operator-confirmed writer revocation, interruption handling and local
compaction rehearsal. The [verification experiments](backup-testing.md#verification-traffic)
record traffic and corruption coverage.

## Workstation setup

Install the native 1Password and Tailscale CLIs. Create distinct Ed25519
SSH Key items for storage administration and receipt signing, enable them
in the 1Password agent and authorize only the storage administrator on
the provider. Keep independent copies of the trusted public fingerprints.

```sh
nix run path:.#backup-admin -- init
nix run path:.#backup-admin -- check-profile
```

Choose a vault and the two key items by number. Check both public identities.
Enter the logical host, its Tailscale address and the Storage Box login.
Compare the scanned provider key for **each** port against an independently
verified publication. Cancel on disagreement. The wizard tests agent signing
and pinned access on port 23, then prints the public Nix trust configuration.
If the host relay is not installed yet, defer the relay check until after
the host is configured. The optional synthetic vault write is for a disposable
test vault only. Decline it on a production profile.

After confirmation the wizard saves a formatted public profile at
`~/.config/backup-admin/profile.json` and creates a 1Password Document named
`backup-admin-profile-HOST.json` in the selected vault, with the logical
host name replacing `HOST`. The original `backup-admin-profile.json` stays
untouched. The wizard downloads the new document
by ID and compares the parsed contents. It never replaces a local file or
an existing document. Use `init PATH` for another local destination.

For a profile created before automatic escrow, or if the vault step failed,
check for a pending document in 1Password and run the following command.

```sh
nix run path:.#backup-admin -- profile escrow
```

Append the profile path for a non-default location. This creates a formatted
document from the validated profile or verifies an identical existing one,
even if the indentation differs. A duplicate title or conflicting profile
requires manual review. The command leaves the local file unchanged.
To recover, download the document to a trusted workstation, check its trust
fields against the reviewed host configuration and run `check-profile PATH`
when the replacement relay is installed.

Preserve independent trust information for recovery. A supplied agent socket
takes precedence over automatic desktop agent discovery on macOS and Linux.

With the default profile, run `backup-admin enroll` while the host wizard
waits. Choose only the enrollment session you started. The admin user needs
a new login session after joining the host's listing group. For older hosts
or an explicit target use `backup-admin enroll NAME`. Use
`backup-admin enroll PROFILE.json` for the same menu with a different profile.
With one argument, a dot or slash indicates a path. Use `./profile` for an
extensionless file. To select both use `backup-admin enroll PROFILE.json NAME`.

Use `backup-admin status` for independent inventory, `backup-admin maintenance`
for a read-only review by service, and `backup-admin recover-host --plan`
for vault discovery without host access. `check-profile` tests both agent
identities and the SSH relay. It does not connect to the storage provider.

## Local preflight

Run from the checkout root. The Nix package supplies Borg 1.4.5, OpenSSH
and the drill runtime. The following commands require no Storage Box access.

```sh
nix run path:.#backup-admin -- doctor
nix run path:.#backup-admin -- self-test
```

For diagnostics only, choose one local identity check. Use a dedicated maintenance key only on
your own trusted workstation. The agent route asks the selected agent to
sign a test with the key matching the public file. A local file may prompt
for its passphrase. Verify the reported fingerprint against your own record.

```sh
nix run path:.#backup-admin -- doctor --key ~/.ssh/storage-admin
nix run path:.#backup-admin -- doctor --agent-key ~/.ssh/storage-admin.pub
```

Add `--require-op` to check that 1Password CLI can list vaults. This can
trigger desktop approval. The tool discards the listing. The agent may be
provided by 1Password or another SSH agent. Having the administrative SSH
key proves neither vault access nor recoverability of encrypted archives.

## Inspect an authorization file

From an independent administrative session obtain the complete current
authorization file for the selected login. Supply the writer's public key
and exact repository basename from the wizard.

```sh
nix run path:.#backup-admin -- verify-entry immich-a4f39bc218d7 writer.pub < authorized_keys
```

This checks the single exact port 23 rule and looks for duplicate or
unrestricted registrations of that key, including the wrapped port 22
representation. It checks only the supplied file. It cannot establish which
file the server uses, whether other login paths exist or whether committed
segments survive compaction. Keep the [provider acceptance checks](backup-testing.md#hetzner-append-only-acceptance).

## Synthetic recovery drill

The self-test uses an isolated local Borg server over pipes, fresh client
state and a 16 KiB random probe. It checks transaction advancement, reopens
the catalog after creation, exports the key, removes the stored repokey
from a private copy and imports the recovered export. It then verifies the
repository and archive IDs and every extracted byte. The temporary directory
is removed on normal exit. The default escrow step is a local JSON round trip.

For an optional real vault rehearsal use a dedicated disposable test vault
and the native authenticated CLI. This command creates and archives one
synthetic item. It never accepts a production repository or real recovery
payload. Do not pass any passphrase, private key contents or token on the
command line.

```sh
nix run path:.#backup-admin -- self-test --test-vault TEST_VAULT_ID
```

The vault ID must be the full 26-character ID. The item template travels
over standard input. The tool reads back by vault and item ID and requests
archival of the matching test item. Archival leaves the item in the vault
archive. After interruption or an ambiguous reply, inspect the unique title
printed before creation and reconcile it before retrying. Package tests use
a fake CLI.

On 2026-12-21 the operator ran the standalone Apple Silicon client with
Determinate Nix 3.11.3, Borg 1.4.5 and 1Password CLI 2.44.0. Desktop
integration permitted direct vault access even though `op whoami` reported
no signed-in account. The drill created, read and archived one synthetic
item. A fresh client imported the recovered key and verified the archive
ID and bytes. This used local Borg storage. The [live workstation rehearsal](backup-testing.md#live-workstation-rehearsal)
also exercised SSH agent signing, Tailscale SSH and recovery against Hetzner.

## Fleet profile and placement escrow

For multiple hosts, save each profile beside `~/.config/backup-admin/fleet.json`.
The existing lab `profile.json` can stay in place. Run `backup-admin init
~/.config/backup-admin/cloud.json` to add the second profile after creating
the parent directory. Use a distinct Tailscale address per host. Verify
machine IDs independently from the console with `cat /etc/machine-id`.
The following example uses fictitious IDs.

```json
{
  "version": 1,
  "hosts": [
    {
      "host": "incus-lab",
      "aliases": ["lab"],
      "profile": "profile.json",
      "machineId": "11111111111111111111111111111111"
    },
    {
      "host": "incus-cloud",
      "aliases": ["cloud"],
      "profile": "cloud.json",
      "machineId": "22222222222222222222222222222222"
    }
  ],
  "placements": {
    "paperless": "incus-lab",
    "kafka": "incus-cloud"
  }
}
```

Run `deploy hosts escrow` after reviewing the inventory and whenever a
placement or identity changes. Each new signed 1Password Document contains
the complete inventory and public profiles, the sequence and the previous
digest. All fleet members must share the vault and receipt signer for this
operation. A repeated export of identical contents verifies the existing
chain. Keep the printed digest and the trusted signer public key somewhere
independent of the vault and workstation. Keep the local `.fleet-head`
checkpoint. If a write is interrupted, verify whether 1Password saved the
document before reconciling the checkpoint. Never overwrite a conflicting
document or silently accept a shorter chain.

On a clean workstation, authenticate to 1Password and run

```sh
deploy hosts import "$VAULT_ID" "$TRUSTED_SIGNER_PUB" "$INDEPENDENT_DIGEST"
```

This verifies the signatures, sequence, vault, filenames, profile bindings
and latest digest before asking to write files. It refuses conflicting files.
Check each machine identity independently before managing a replacement host.
Service credentials and signed maintenance evidence have separate recovery
procedures. Fleet import only restores the public configuration.
