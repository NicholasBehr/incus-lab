# GitHub Actions test index publisher

[Publish test provisioning index](../.github/workflows/provision-index.yml)
renews the public stream references from one approved test fleet. Publication
is disabled by default. This is an experiment with synthetic identities.
Production inputs are rejected. No host deployment, Storage Box access,
Borg access, Tailscale connection or Kafka credential is required.

## Rehearse

From a checkout, run the same Rust publisher against temporary keys and
verify its output with the [host verifier](../tests/provisioning/src/distribution/index.rs).

```sh
nix run --max-jobs 1 --cores 1 path:.#provision-demo -- --distribution
```

After merging, a manual dispatch on main with the repository variable
`PROVISION_INDEX_ENABLED` unset or disabled runs only the rehearsal.
This job uses no signing environment and uploads nothing.

## Approval and signing boundary

The administrator reviews the complete test fleet after storage readback.
Keep the approval signer offline and distinct from both the grant signer
and the online renewal key. Use a test-only GitHub environment named
`test-index-publisher` restricted to protected main. Protect edits to the
workflow, publisher, Nix build inputs and approval files. Any code running
in the signing job belongs to the trust boundary.

Commit only the reviewed public `provisioning/approved/fleet.json` and its
detached `fleet.json.sig`. Each host entry contains an opaque host ID, the
SHA-256 digest of the installed age recipient and all its approved stream
heads. Each head includes a deployment ID, positive sequence and the SHA-256
of the exact signed encrypted record. Keep withdrawal entries. A gateway
with no assignments has an empty heads array. Never commit credentials,
private keys, vault records or actual production inventory.

Example shape with illustrative digests and a deliberately expired approval:

```json
{
  "schema": 1,
  "project": "test",
  "valid_until": 1,
  "hosts": [{
    "host": "vm",
    "installation": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "heads": [{
      "deployment": "archive",
      "sequence": 1,
      "digest": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    }]
  }]
}
```

Set an explicit finite approval deadline in Unix seconds. On the trusted
client, sign the exact reviewed bytes and calculate the independent pin.

```sh
ssh-keygen -Y sign -f "$APPROVAL_KEY" -n incus-lab-provisioning-approval-v1 provisioning/approved/fleet.json
shasum -a 256 provisioning/approved/fleet.json
```

Configure the following in the restricted environment.

| Setting | Purpose |
| --- | --- |
| Variable `APPROVAL_PUBLIC_KEY` | Trusted offline Ed25519 approval public key |
| Variable `APPROVAL_SHA256` | Exact reviewed fleet file digest in lowercase hex |
| Variable `INDEX_PUBLIC_KEY` | Ed25519 renewal public key pinned independently at host enrollment |
| Secret `INDEX_SIGNING_KEY` | Dedicated test renewal private key in OpenSSH format, usable without prompting |

Only after establishing those controls, the operator can set the repository
variable `PROVISION_INDEX_ENABLED` to `true`. Each fleet change requires
a new approval and independent pin update. A mismatch stops renewal. Manually
dispatch a fresh run after updating the pin. Normal scheduled renewals need no
workstation access. No approved input or environment secret is included in
this checkout.

## Publication and recovery

The workflow serializes runs, checks the main tip before signing and uses
a fresh workflow run number as the generation. Retries of an existing run
are skipped. Use a new dispatch to retry. Keep the workflow identity stable.
If its counter resets, stop and reconcile the highest accepted generation
before re-enrolling. A failed run may leave a gap in index generations.
Individual grant streams still require continuous sequences.

The [publisher](../packages/provision-index/src/main.rs) verifies the exact
approval signature and digest, validates scope, signs each index and checks
its own output against the pinned renewal public key. Expiry is the earlier
of one hour after signing and the administrator's deadline. A partial batch
never reaches the upload step. The job uploads only the signed JSON files
as `test-provision-index-<run-number>`, retained for two days. The repository
token has read-only contents permission. Restrict artifact readers as they
can see the public metadata of the whole test fleet.

Runs are scheduled at minutes 7, 27 and 47, on approved file changes on
main and on manual dispatch. [GitHub scheduling](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule)
can be delayed or dropped. Expiry remains binding during an outage.
The future host downloader should verify a successful run of this specific
workflow on main, enforce transfer bounds, require the signed generation
to match the run number and apply [local freshness checks](provisioning-distribution.md).
Never use artifact retention as a validity window.

The artifact also includes `_approval.json`, with the original fleet bytes
and detached administrator signature. The [test host](host-reconciliation.md)
independently verifies the offline approval and its exact assignment before
accepting the online renewal. The proof exposes public metadata for the
entire approved test fleet to every artifact reader. Keep it private.
Previously approved state may still be replayed to a host that has not
observed a newer index while the older approval remains valid. Retain
independent writer revocation and fencing. Live artifact retrieval and Kafka
hints remain future work.
