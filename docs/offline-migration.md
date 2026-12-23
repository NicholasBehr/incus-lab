# Preview a move between Incus hosts

The workstation supports **planning only**. It cannot transfer ownership.
Leave a live Kafka broker where it is. Provision Kafka on a new host only
after establishing that the intended service and identity are unused.
Changing the placement map does not migrate a service.

Review the [fleet profiles](fleet.md), escrow the actual current placement
and check the independent fleet digest. Import the source release on the
destination without starting a second guest. Use an interactive terminal
with Tailscale SSH, 1Password and the selected agent identities.

```sh
deploy hosts --json
deploy -H lab status kafka --details
deploy -H cloud images kafka
deploy migrate kafka --from lab --to cloud --plan
```

The command resolves aliases to distinct pinned machines and verifies the
signed placement history against the loaded profiles and local checkpoint.
All configured hosts must answer. The service must appear exactly once on
the recorded source. A conflicting service ID on another host blocks the plan.

The source needs a current signed recovery pair. The destination needs the
exact verified image, revision, kind and version. The normal creation
preflight checks its profile, project quotas, host capabilities, devices,
instance name and volume names. If admission fails, run the exact
`deploy -H DESTINATION create NAME FINGERPRINT --plan` shown in the error
to see its detailed diagnostics. Keep `--plan` on that command.

The workstation validates the escrow key against the Storage Box, reads
the manifest and image metadata and compares the repository and both
archive IDs with the source doctor's independent view. The transaction and
catalog must stay stable during this check. Missing or inconsistent signed
backup evidence and recorded revocation block the preview. External disks
or different pool layouts require separate review. The preview reports the
logical data size and illustrative transfer times at two rates. Measure
actual bandwidth and include shutdown, final backup, writer replacement,
verification and application startup in the outage budget. Metadata
validation cannot replace a restore drill.

No hosts are locked or changed by the preview. Capacity, placement and
archive observations can become stale. The preview grants no permission
to stop the source or create another copy. The workstation refuses
`deploy migrate` without `--plan`.

## Cutover release gate

An offline handoff will require a signed journal on both hosts and
independent escrow, reboot-persistent fencing, a final stopped capture,
confirmed source writer revocation and a service-specific predecessor
record for historical archive provenance. These safeguards must also
cover interrupted and reverse transfers. Keep the original site active
and authoritative until those [transfer tests](incus-cloud-plan.md#8-add-offline-migration-as-a-separate-release)
pass. Never use blank-host recovery to bypass a host name check.
