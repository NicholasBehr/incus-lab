# Autonomous host reconciliation rehearsal

The [Rust test host](../tests/provisioning/src/distribution/agent.rs) runs
against the compiled synthetic inventory, locally staged Actions artifacts
and a disposable read-only SFTP server. It updates its encrypted grant cache
and reports decisions. The ordinary loop and distribution rehearsal cannot modify Incus,
operate Borg, contact GitHub or connect to a hosted Storage Box. A separate
[opt-in lifecycle fixture](lifecycle-executor.md) uses disposable test resources.

## Run the complete rehearsal

```sh
nix run --max-jobs 1 --cores 1 path:.#provision-demo -- --distribution
```

The fixture starts a real publisher process, starts and stops the autonomous
loop, and launches one-shot processes against the same temporary state.
A fresh run creates new keys and removes the test directory on exit.
No enrollment, live network, account or privileged guest is required.

The binary also exposes `--host-loop` and `--host-once` for an already
prepared disposable fixture. Run them from its private root. The fixture is
trusted local test infrastructure. The SFTP subprocess starts in `box` and
has no network transport or filesystem jail. Do not run against a directory
provided by an untrusted party. The rehearsal builds the following tree.

| Path | Contents |
| --- | --- |
| `host/id` | Logical test host in the compiled Nix inventory |
| `host/identity` | Disposable age identity |
| `host/allowed`, `host/index-allowed`, `host/approval-allowed` | Pinned OpenSSH allowed signers for administrator, index and approver respectively |
| `host/seen` | Pairing digest initially, then highest verified signed index |
| `host/applied` | Last fully applied generation and encrypted envelopes |
| `host/local.json` | Synthetic local observations by deployment ID |
| `host/status.json` | Checking, blocked or a decision report without secrets |
| `inbox/test-provision-index-N/` | Complete staged artifact with host JSON and `_approval.json` |
| `box/DEPLOYMENT/SEQUENCE/record` | Signed, encrypted SFTP record |
| `wake` | Optional file whose modification time simulates a notification |

## Decision process

1. Reconcile at startup and every five minutes. A changed wake timestamp
   can trigger an earlier check after a five-second cooldown. Ignore its
   contents. A missed hint cannot stop periodic reconciliation.
2. Take a nonblocking exclusive lock on the host fixture and mark status
   checking. Discover the highest numeric run in the local inbox. An
   incomplete newest publication blocks processing. Never select an older
   run as a fallback.
3. Check the run number, installation identity, project, host, index signature
   and freshness. Independently verify the original signed fleet approval.
   Compare the exact host stream heads and enforce the approval deadline.
   Persist the verified index before any SFTP reads.
4. Validate each assigned stream against its encrypted checkpoint. Verify
   all missing records in memory. Reject unknown streams, duplicate repository
   assignments, broken chains or disagreement with the approved digest.
   Recheck freshness and the latest staged generation before atomically
   replacing the host-wide applied cache. Partial progress never authorizes
   a subset of the proposed batch.
5. Evaluate local observations on every pass, even when the grant is
   unchanged. Only a matching repository and operation with an explicit
   empty reservation can produce a creation plan. Existing history without
   the instance produces a recovery decision. Unknown or conflicting evidence
   requires review. A withdrawal does not delete data. Preserve orphaned
   deployments for inspection.

A failed pass records blocked status and leaves the last complete cache
available as evidence. The cache is insufficient authority to perform a
mutation. Once a newer index has been verified, even a restart with an
older inbox cannot restore the old grant. A missing checkpoint needs
independent recovery.

## Remaining boundaries

The timer and timestamp input exercise local scheduling. A live transport
would stage only authenticated, size-bounded artifacts from successful runs
of the pinned workflow and branch, atomically installing each complete
directory. A Kafka listener could touch the wake file after a bounded,
validated hint. No broker, topic or ACL changes are part of this experiment.

The local observation file stands in for independent Incus, backup and
lifecycle evidence. The host directory lock only serializes test consumers.
A future executor must revalidate identity, authority, capacity, history,
journals and the release under the existing lifecycle lock before taking
any action. Follow the [service contract](service-contract.md) for backup,
offline validation and data-preserving recovery.
