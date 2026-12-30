# Signed provisioning records on the Storage Box

The [provisioning contract](provisioning-contract.md) separates the reviewed
inventory, administrative authorization and observed state. Use SFTP for
small encrypted grants. Keep service backups in their existing independent
Borg repositories and keep each deployment's recovery record in 1Password.

## Local rehearsal

See the [autonomous test host](host-reconciliation.md) for the local polling
loop, durable checkpoints and independent offline approval verification.

```sh
nix run path:.#provision-demo -- --distribution
```

The [Rust fixture](../tests/provisioning/src/distribution.rs) exercises one
deployment stream from the synthetic test inventory. It generates disposable
age identities and an SSH signing key. OpenSSH's SFTP client talks directly
to a local sftp-server subprocess over pipes. The publisher uses a writable
server. The reader uses the same directory with the server's read-only flag.
The test uses no SSH connection, real credentials, vault, Incus or Borg.
It removes its temporary directory, including keys, when finished.

The server's starting directory is **not a jail**. This tests SFTP operations
and read-only mode, not network authentication, provider directory isolation
or actual Storage Box authorization. The demo has no remote endpoint option.

## Proposed access model

[Hetzner documents](https://docs.hetzner.com/storage/storage-box/general/)
subaccounts with a dedicated directory, a read-only setting, separate SSH
authorized keys and port 22 SFTP. Confirm these properties for the selected
account before adopting this design. Reserve one reader subaccount per
installation, including a gateway if it needs private records. Count polling
against the account-wide connection budget. Use a dedicated distribution
account if an appropriately scoped publishing credential cannot be isolated
from backup storage.

| Actor | Access |
| --- | --- |
| Trusted admin client | Publish signed ciphertext. Keep signing authority separate from storage authentication. |
| Host installation | Read its own directory with an installation-specific SFTP key. Pin the server identity independently. |
| Host backup runner | Existing repository-restricted append-only Borg writers. Never use them for SFTP. |
| Guest | No distribution credentials. Receive only local application configuration. |

A new installation generates its own age identity and SSH reader identity.
Pair their public keys with the operator at the console. Bind the reader
endpoint, pinned host key, administrator verification key, project, logical
host and installation generation to that pairing. Preserve the local private
keys across routine root rotation. Replacement requires a new pairing and
revocation of the old reader and writers. Never reuse a previous installation's
directory for an active replacement.

## Publication and consumption

Use a separate stream per installation and deployment. The fixture models
the interior of one such directory. Numbered directories contain one committed
file named `record`. No mutable latest pointer is required.

1. Verify the reservation, repository ID, restricted writer and independent
   escrow readback. The fixture substitutes synthetic values for those checks.
2. Encrypt the scoped grant to the installation with age. Sign the exact
   armored ciphertext with OpenSSH in the `incus-lab-provisioning-v1`
   namespace. Store ciphertext and signature together in one JSON envelope.
   The encrypted body identifies the assignment, protected roles, installation
   key digest, repository, writer, escrow reference, operation and sequence.
   Each successor binds the digest of the previous complete envelope.
3. Claim a new sequence directory. Upload `pending`, retrieve and compare,
   rename to `record`, then verify committed bytes by readback. Never overwrite
   an existing sequence on retry. An interrupted publisher must inspect the
   reservation and compare against the exact saved envelope before resuming.
   SFTP write access itself does not guarantee append-only storage.
4. Fetch the next numbered record using the read-only identity. Verify the
   signature against the local pin before decrypting. Compare with the
   independently verified deployment assignment and installation, check
   sequence continuity and persist the envelope with an atomic local rename
   and directory sync. Serialize consumption per stream in the host runner.
   Missing, damaged and rejected records cannot authorize new operations.
5. A signed withdrawal advances the same stream without credentials. Block
   future actions. Separately revoke the old writer on storage, confirm denial
   and fence the old owner before any transfer. Withdrawal does not delete
   an instance or remove data. Previously downloaded keys cannot be recalled.

## Independently signed provisioning index

The [index verifier](../tests/provisioning/src/distribution/index.rs) uses
a second Ed25519 key and the OpenSSH namespace
`incus-lab-provisioning-index-v1`. The host pins both public keys at pairing.
The index contains no writer credential, repository URL, 1Password item,
SFTP path or executable command. Deployment IDs can still reveal inventory,
so keep the publication private and use opaque IDs where appropriate.

Each installation receives a complete signed snapshot. It binds the project,
logical host ID, installation key digest, schema, index generation, issue
and expiry times. Each entry identifies a deployment, the latest record
sequence for that deployment and the SHA-256 digest of its exact signed
envelope. Index generations advance independently of record sequences.
A renewal may advance the index without changing a single grant.

1. At pairing, authenticate the initial signed index digest out of band.
   The fixture starts with an empty index. Losing the saved checkpoint
   requires independent recovery. Never initialize it from a storage listing.
2. After uploading and reading back the encrypted record, publish the
   new signed index through a separate trusted channel. The [test Actions publisher](provision-index-publisher.md) renews an
   independently pinned, administrator-signed fleet and uploads a run artifact.
   The demo passes its signed bytes to the host verifier locally.
   The publisher should verify the approved assignment and prior index before
   signing. Never give it the grant signing key or the vault session.
3. Verify the signature, installation, time window, unique entries and
   monotonic generations. Preserve withdrawn entries. Reject disappearing
   streams and conflicting digests at the same sequence. Exact retries are
   idempotent. Store the newest verified index durably before contacting SFTP.
4. Read forward from the last applied envelope. Validate every signature,
   scope, sequence, predecessor digest and repository binding. Only apply
   the final envelope when its digest matches the index. A host that missed
   creation and withdrawal together must never activate the intervening grant.
   If storage is behind, defer the operation and retry the same index. An
   older index cannot restore authority. The prior envelope on disk is
   recovery evidence and cannot authorize a new action on its own.

The fixture exercises one stream, a deterministic clock, a maximum validity
of one hour and at most 64 records per catch-up. These are experiment limits.
Index renewal must work while the administrative laptop is offline. A future
automated publisher can renew the last independently approved snapshot.
Choose a lifetime based on acceptable revocation delay and outage tolerance.
Require trusted time and a fresh verification at the point of mutation.
An attacker withholding *both* channels can hide an unseen withdrawal until
expiry. For urgent changes, fence the old owner and revoke its writer directly.
Preserve data and existing protection when fresh authorization is unavailable.

## Kafka's role

Use Kafka to reduce discovery delay and report convergence. A proposed
`provisioning.changed.v1` hint carries an opaque installation identifier
and a generation. Coalesce duplicates and rate-limit fetches. A hint never
advances the local checkpoint. A newer hint can prompt a refetch, but its
number cannot permanently suppress a verified generation. Fetch the index
from the configured independent origin on boot and on a timer as well.

A separate proposed `provisioning.status.v1` observation reports the last
verified and last applied generations, with bounded reason codes for pending
or blocked work. Scope writes to each host and avoid credentials or private
inventory. The admin client can disconnect immediately after publication.
A missing acknowledgement is an observation gap, never permission to create
another repository or repeat a destructive action.

The [lab broker](kafka.md) runs on the Incus host it would help recover.
Keep initial enrollment, polling, the broker's own restoration, backups and
withdrawal processing operational with Kafka unavailable. The proposed
topics remain unimplemented and Actions publication defaults to disabled.

## Remaining acceptance

Live publication acceptance, the authenticated download client, trusted clock, durable
publisher journal, lifecycle integration and provider acceptance are still
outstanding. The fixture limits envelope parsing to 128 KiB after local
transfer. Enforce byte and time limits during remote transfer as well.
Before any hosted rehearsal require an explicitly authorized disposable
target, agreed storage and cumulative transfer limits, fresh test credentials
and an isolated Incus test guest. Verify read-only enforcement, directory
isolation, rename behavior, revocation and cleanup there.
