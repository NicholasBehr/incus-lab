# Service backups

`incus-backup` is a host-local Rust runner packaged by Nix. It backs up each
eligible `prod` service's exclusive `/persist` filesystem volume and optional
`/persist-data` filesystem volume, plus recovery metadata. It excludes instance
roots, host state, `/data`, other external mounts, unattached volumes, and every
non-production project. Agents use only the outer `test` project; the unattended
runner uses the host's local Incus socket and ZFS tools.

The production configuration keeps backup disabled. Consult the
[backup regression guide](backup-testing.md) for disposable validation; enabling production and supplying real credentials are operator
steps. No real production service or repository is used by the tests.

## Configuration

```nix
services.incusBackup = {
  enable = true;
  package = pkgs.callPackage ../../packages/incus-backup/package.nix {};
  repository = "ssh://REPOSITORY@HOST/./repo";
  schedule = "*-*-* 02:00:00";
  verificationSchedule = "Sun *-*-* 03:00:00";
  passphraseFile = "/var/lib/incus-backup-credentials/passphrase";
  sshKeyFile = "/var/lib/incus-backup-credentials/append-only-key";
  knownHostsFile = "/var/lib/incus-backup-credentials/known-hosts";
  maintenance = {
    enable = true;
    schedule = "Sun *-*-* 05:00:00";
  };
};
```

Schedules use the host timezone, currently `Europe/Zurich`. Persistent timers
catch up missed runs. Choose verification and pruning windows large enough
for the repository: all commands share a nonblocking host-wide lock, and a
conflicting invocation fails visibly rather than running concurrently. Monitor
unit failures and the age of each service's latest verified archive.

Systemd loads credential files at execution; secrets never enter the Nix store.
On the host, `sudo service-enroll enroll borg` asks whether the repository is
new or existing. For a new repository it generates a 48-byte random passphrase;
for an existing repository it accepts the current passphrase without terminal
echo. Both paths generate a fresh Ed25519 SSH keypair in the persistent, root-only
`/var/lib/incus-backup-credentials` directory. It refuses to replace any existing
file. The command prints only the public key for registration with the backup
provider. Grant this key append-only access. Use
`sudo service-enroll recovery borg 'ssh://USER@HOST/./REPO'` in a private terminal
after the repository is initialized and its SSH host key is pinned. It queries
the live repository and displays its URL, ID, encryption mode, Borg version,
encrypted key export and passphrase. Save that repository recovery record in
1Password. The SSH keys are replaceable through the BorgBase account, and the
provider's published SSH host key can be verified and pinned again on a new host.
Retain independent access to the BorgBase account and verify the 1Password copy
by a separate restore rehearsal.
The CLI does not contact or write to 1Password and cannot attest that a copy was
saved. Do not run the recovery display in a recorded terminal session.

For a new BorgBase repository, initialize it with a temporary full-access key
from an operator machine, then remove that key's repository access. The host's
enrolled key needs append-only access to the initialized repository. Keep
full-access recovery access outside the host and configure BorgBase's Compaction
tab for scheduled cleanup after reviewing the retention schedule.

The repository endpoint and its SSH host key must be obtained from the provider
after repository creation. Pin the verified key in the declared `known-hosts`
file; the generator does not trust a key fetched over an unauthenticated network.
The Borg repository must already be initialized with the selected passphrase
before enabling the backup unit. `service-enroll status` checks the local
generated material; it does not assert that the remote repository is configured.
The recovery display refuses an unavailable repository, unknown encryption mode,
or missing key export; locally generated credentials alone are incomplete.
The current host recovery workflow supports Borg 1 `repokey` and
`repokey-blake2`. A `keyfile` repository needs a separate persistent Borg key
file and explicit key-location configuration before it can be used here.
SSH requires a pinned host key, noninteractive public-key authentication, and
bounded connection/keepalive timeouts. Backup and verification use the
append-only key. Scheduled pruning uses that same key. The encrypted Borg 1
repository must already exist; unencrypted repositories are rejected.

Borg security state and journals live under persistent `/var/lib/incus-backup`;
rebuildable cache data lives under `/var/cache/incus-backup`. The systemd units
set `BORG_HOST_ID=%H@%m` so changes in network interfaces or command PATH do not
prevent recognition of stale local locks. Machine identity persists across
host root rollback. Never clone that identity to a concurrently active host.
See [Borg environment variables](https://borgbackup.readthedocs.io/en/1.4.4/usage/general.html).

## Capture, upload and cleanup

`incus-backup plan` prints a read-only JSON plan and exits unsuccessfully for
contract violations. Discovery uses Incus's structured API, explicit `prod`
scope, and argument arrays. It validates canonical volume names, actual pool
type, filesystem content, exclusivity, independence from instance deletion,
allowed pool placement, and explicit VirtioFS without unsafe caching for VMs.
An invalid service is reported and untouched; independent valid services may
still complete, but the overall run reports failure.

`incus-backup run-service NAME` uses the same pipeline for exactly one production
service. The credential-bearing `incus-backup-service@NAME.service` template calls
it for `service-deploy rotate`; scheduled backups still call `run` for all services.

Each archive is a complete recovery point for one service. Scheduled runs capture
services sequentially, not at one shared instant. A targeted run adds a new archive
for that service and leaves other services' archives unchanged; it does not fill
an archive with older data from other services. Restore each service from its
chosen archive. Applications needing consistency across multiple services require
additional coordination; the shared repository alone does not provide it.

`incus-backup run` first checks encrypted repository access. Before each new
capture it requires at least 10% free pool capacity and `minimumFreeBytes`
(default 256 MiB). It durably records the instance UUID, original state and
intended snapshot set, gracefully stops a running instance, verifies it is
stopped, and snapshots every owned volume before restarting it. Intentionally
stopped instances stay stopped. No forced shutdown is used.

Upload reads read-only ZFS snapshot mounts at stable per-service staging paths
under `/run/incus-backup`, never live persistence directories. Replay also
cleans matching stale mounts left by process death after archive commit.
One archive contains both volumes from one quiesced point:

```
manifest.json
config/instance.yaml
config/expanded.yaml
config/volumes.json
volumes/persist/
volumes/persist-data/       # only if declared
```

Archive names are `HOST--prod--SERVICE--incus-backup-UNIXNANOSECONDS-PID`.
The manifest records logical paths, source pools and datasets, snapshot GUIDs,
original state and clean-shutdown consistency. New manifests also contain the
UTC capture time as Unix seconds, `user.service.revision` when available,
`volatile.base_image`, image properties, ownership/idmap settings, device
mappings, volume properties and excluded dependency references. Keep release
artifacts and declarative source revisions independently; exported volatile
configuration is evidence, not replayable desired state.

The runner verifies committed archive paths and manifest. Before deleting local
snapshots it performs Borg data verification, confirms the live instance and
exclusive attachments still match, and checks snapshot dataset identity and
GUID. Only its exact snapshots are deleted. A successfully cleaned journal is
retained as an audit record. There is at most one active capture per service;
upload failures preserve the complete set and retry that point before creating
another. Successful local snapshots are therefore bounded by upload/verification
completion, not an arbitrary expiry that could destroy the only pending copy.

## Interruption and lifecycle recovery

| Durable phase | Next action |
| --- | --- |
| `prepared`, `quiescing` | Ambiguous or partial capture; automatic replay refuses this service. Inspect state and snapshots. |
| `snapshotted` | Complete set; revalidate identity and resume only if originally running. |
| `resumed` | Retry upload of the same set; an already committed matching archive is verified and reused. |
| `archived` | Verify off-host data and retry exact snapshot cleanup. |
| `cleaned` | Complete; no further action. |
| `abandoning` | Retry the explicitly requested abandonment after checking identity. |
| `abandoned` | Rejected capture; snapshots remain for operator inspection. |

After inspecting an ambiguous capture, `incus-backup abandon-capture POINT`
resumes an originally running service only after identity and attachment checks,
and marks that point abandoned. It never combines partial snapshots, deletes
those snapshots, or restores data. The operator may separately remove the exact
rejected snapshots after deciding they are no longer needed. Corrupt journals
and changed identities require manual investigation.

Use `incus-backup with-lock -- /path/to/reviewed-upgrade-script` for root changes
and data migrations. It rejects pending captures, durably records the lifecycle
operation, and passes its lock to the child. Successful exit clears the marker.
Failure, a missing executable, supervisor death, or host reboot leaves the marker
and blocks new captures and maintenance. Inspect the operation and service
state, then explicitly run `incus-backup resolve-lifecycle ID`, using the ID in
`/var/lib/incus-backup/journals/.lifecycle`. This acknowledges reconciliation;
it does not repair or roll back the service. `with-lock --require-backup NAME UNIX_NANOSECONDS -- COMMAND` additionally requires
a cleaned, verified capture newer than the supplied start time for the current
instance UUID and owned volumes. It passes the selected recovery point to the
child; an old successful unit result alone is insufficient. `service-deploy` uses
this check automatically after its targeted backup completes. No additional
persistent deployment record is introduced.

The lock prevents resolution while
the child still holds it. Upgrade scripts must run synchronously and must not
invoke another backup command while holding the lock.

## Verification and retention

`incus-backup verify` runs Borg `check --verify-data` without repair. The weekly
verification unit does the same. `prune-dry-run` reports per-service retention;
`prune` keeps 7 daily, 4 weekly, 12 monthly and 3 yearly points according to Borg
1 semantics. It discovers historical services from repository manifests, so a
deleted service still has a retention series. Exact archive-prefix membership
is checked before mutation, and other hosts/projects are excluded. Invalid or
ambiguous manifests fail closed. Mutation requires no pending captures or
lifecycle operation and a full data check. The maintenance unit runs prune
with the append-only backup key. Configure scheduled server-side compaction
in BorgBase to reclaim logically pruned segments.

Borg append-only access protects committed segments from reclamation; it does
**not** prohibit logical archive deletion. The synthetic SSH test verifies this
distinction. Investigate unexpected missing archives before BorgBase compacts:
compaction permanently removes logically deleted data, including data marked
for deletion by a compromised client. Keep BorgBase account/recovery access
separate from the host's append-only key. See
[BorgBase append-only behavior](https://docs.borgbase.com/repositories/append-only).

For recovery use [the restore procedure](restore.md); for upgrades and schema
compatibility use [the service contract](service-contract.md). Host recovery is
Git-based and described in [recovery.md](recovery.md).
