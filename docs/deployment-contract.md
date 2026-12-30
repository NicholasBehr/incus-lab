# Deployment configuration experiment

See the [lifecycle design and audit](lifecycle-executor.md) for execution and recovery.

This proposal runs alongside the [current service contract](service-contract.md).
The [provisioning preview](provisioning-contract.md) consumes the public provisioning view. The experimental inventory does not change the production installer,
guest declarations or backup runner.

## What changes when a deployment changes?

A system release defines capabilities, application checks and persistent
data requirements. Each deployment allocates resources and selects policies.
Two Paperless deployments can share an image while using different pools,
memory limits, schedules and upgrade policies. Their Borg repositories,
writers and independent 1Password recovery items remain separate.

The keys of `hosts` and `guests` are stable deployment IDs. Keep the key when
renaming an instance or transferring it to another host. Never reuse a retired
ID. A new installation of a logical host receives fresh machine and enrollment
identities. The host ID in the inventory references the logical deployment.
It is distinct from the machine ID and the four-byte ZFS host ID.

The [example inventory](../tests/deployment-contract/fixtures.nix) declares
two Incus hosts, a gateway, two Paperless deployments and a Kafka deployment.
All inputs are synthetic. Evaluate the entire inventory before consuming any
host's plan. The [compiler](../lib/deployment-inventory.nix) emits these views
keyed by host ID.

| View | Consumer | Contents |
| --- | --- | --- |
| `install` | Interactive installer | Host type and disk plan |
| `runtime` | Local host reconciler | Hostname, project budget, connection limit, upgrade policy and assigned guests |
| `provisioning` | Administrative client | Host assignment, deployment IDs, service types and protected volume roles |

All three carry schema, project, logical host ID and host type. No view
contains secrets, a release channel, a selected version or observed status.
Nix inputs are trusted reviewed code. Consumers should receive validated
data, never evaluate downloaded Nix expressions.

## Applying changes

The following rules are design requirements for future Rust consumers.
A valid declaration alone never authorizes a mutation.

| Change | Required handling |
| --- | --- |
| Install disk IDs, topology or ESP sizes | Show installer drift. Require local disk verification and explicit installation or recovery. Never repartition during reconciliation. |
| Hostname or network identity | Review identity, DNS and enrollment consequences before applying. |
| CPU, memory, quota or budget | Recheck live capacity, quota and compatibility under the lifecycle lock. Defer disruptive changes for review. |
| Pool move, volume removal or reduced protection | Explicit migration with verified recovery coverage. Never shrink or delete volumes from an inventory diff. |
| Backup windows or upgrade policy | Apply validated compatible policy at the next safe boundary. Preserve in-flight operations. |
| Retention reduction | Review impact separately before pruning. No automatic compaction authority. |
| New assignment | Wait for matching signed provisioning evidence. Existing history requires a recovery decision. |
| Reassignment or host replacement | Fence the previous owner, revoke writers, re-enroll and authorize the destination before activation. |
| Missing declaration or authorization | Preserve the installation and recovery data. Report drift and require explicit retirement. |

The administrative client compares provisioning inputs with independently
verified records. It should list missing, matching, conflicting and orphaned
records. A missing record triggers investigation before allocating a second
repository. Provisioning must verify independent 1Password escrow before
issuing authority. Bind authorization to the project, logical host, current
installation key, deployment ID, service, repository identity and protection
scope. An attested inventory and a current authorization are separate
requirements. Reject replayed generations and reconcile ownership from
independent evidence after loss of local state.

Kafka can wake the reconciler. A scheduled check must also work without it.
A missing or invalid update leaves the last verified configuration in place.
An explicit revocation still blocks the affected operation. A replacement
host cannot inherit authority by replaying a previous installation's files.

## Schema 1 choices for the experiment

- One project per inventory. Only `prod` and `test` are valid. The project
  must match independently enrolled credentials and local project restrictions.
  Isolate test storage, identities, journals and trust roots. The fixture never
  provisions real credentials or contacts a provider.
- The Incus plan uses the existing four fast disks, three bulk disks and
  four ESPs. The gateway plan accepts the current sda and vda targets.
  Disk strings alone cannot establish distinct physical device identities.
- CPU is a positive count. Memory and disk allocations are positive integer
  MiB. The prototype checks aggregate declared ceilings against one project
  budget, including disposable roots on fast and all owned volumes. This is
  conservative for the current overcommitted lab. Live free space, snapshots,
  system overhead and reservations need a separate admission check.
- `backupConnections` defaults to one per host. Provider-wide capacity and
  workstation reserves need validation across all inventories using an account.
- Every guest is a container. The default persist volume is 4096 MiB on fast
  and always protected. A service requirement specifies either a required
  data volume with a minimum size or no data volume. Data backup defaults
  on. Opting out also requires service permission in this prototype.
- Empty backup windows select manual backups. Mandatory lifecycle backups
  still apply. Retention supports positive counts for last, daily, weekly,
  monthly and yearly. The existing time-based `within` policy is outside this
  prototype. Automatic guest upgrades require scheduled backups.
- Manual upgrades are the default. Patch and minor are the only automatic
  policies. Initial installation selects the latest verified compatible
  release. Track installed releases and rollback holds in durable operational
  state. Restore the exact image paired with the recovery point before
  considering newer releases. Major upgrades need explicit review.
- The fixture uses illustrative service requirements. Production adoption
  requires release-owned requirements, compatibility checks against the
  selected release and migration of the existing deployment formats.

## Inventory validation in CI

The [inventory check](../tests/deployment-contract/ci.nix) evaluates the
synthetic declarations with the pinned Nix library and writes the three
views for each host as JSON alongside the assertion results. Its inputs
exclude guest images, host systems and the rest of the checkout. The
assertions run when Nix evaluates the check derivation, including when
the resulting JSON is already cached.

The [assertions](../tests/deployment-contract/check.nix) exercise additional
deployments of an existing service, assignment to a different host, resource
changes and disk changes. Adding a deployment must preserve every other
assignment. Moving one must leave exactly one owner in both runtime and
provisioning views. A memory resize must preserve provisioning scope and
the install plan. Invalid owners, inconsistent protection and exhausted
resource budgets fail validation.

This check exercises the synthetic schema. Changes to existing production
guest deployment files still follow the guest version and release rules.
The check publishes no provisioning authority and performs no host actions.

## Reproduce

From the repository root, evaluate the example, run the assertions and then
run the [shared boot experiment](../tests/shared-host/README.md) sequentially.

```sh
nix eval --impure --json --file tests/deployment-contract vm.runtime
nix eval --impure --json --file tests/deployment-contract vm.provisioning
nix eval --impure --json --file tests/deployment-contract/check.nix --apply 'check: check {}'
nix build --max-jobs 1 --cores 1 --no-link path:.#checks.x86_64-linux.deployment-inventory
python3 tests/shared-host/boot.py
```

The boot experiment consumes only the Incus installation plans. The system
still uses a fixed synthetic site policy. Running the host with the generated
runtime view requires a separate implementation and acceptance test.
