# Deploy and rotate a guest

For guided operation from a workstation or the host, see the [deployment console](deploy-console.md). The commands below cover the underlying host tools.

Run these commands as the operator **on the Incus host**. The host bundles
`deploy-guest`, `enroll-service`, `gh` and `backup-guests`. The CLI always uses
the local Incus socket and acquires the backup lifecycle lock automatically.
Agent credentials remain restricted to `test`; production is operator-only.

## Prepare the host once

Follow the [host install runbook](installation.md) for Tailscale and Incus
management. Set up [Borg credentials](backup.md#credential-enrollment)
before production rotation or removal. As `admin`, prepare the persistent
checkout and enroll GitHub for repository contents, Releases, Actions and attestation reads.

```sh
git clone https://github.com/NicholasBehr/incus-lab.git /home/admin/incus-lab
sudo enroll-service enroll github
sudo enroll-service status
```

Reuse an existing checkout owned by `admin`. Imports read the exact image
source commit in that checkout regardless of your working directory or branch.

## Build, import and create

Each production guest has a stable `MAJOR.MINOR.PATCH` service release in
`guests/<service>/VERSION`. This version covers the complete guest and its
deployment contract. Use a major bump for incompatible changes, a minor bump for
compatible features and a patch bump for fixes. Document data compatibility and
recovery separately for upgrades that change persistent formats.

PR CI compares the base commit with the proposed merge. It evaluates the image
and metadata derivation paths and the deployment definition for each unchanged
version, including dependencies shared through Nix. Changed inputs require a
bump even if the final bytes might be identical. A version-only release is valid.
Run from the repository root with a current `origin/main`, or supply a base ref.

```sh
nix run path:.#guest-changes -- origin/main
```

The check is read-only. Choose the highest applicable impact for each guest
using the [release criteria](../AGENTS.md#guest-release-versions). Edit each
VERSION file, rerun the check and explain the choices in the PR.
On the first rollout, every new VERSION triggers a build.
On a main push, [preparation](../.github/workflows/prepare-guest.yml) builds
each bumped guest at that revision, embeds the revision in the image metadata
and boots the final image offline. This replaces the generic offline check for
that release in the main run. Preparation stages the ZIP and an acceptance
receipt with the tested checksum manifest, artifact ID and ZIP digest in the
same run. Both are retained for 30 days. The existing name format, such as
`immich-1.4.1-37ab912e-attested`, alone does not prove acceptance.

After all required checks pass, the [signing workflow](../.github/workflows/build-guest.yml)
checks the receipt against the artifact, main revision and run, attests the
manifest and publishes the exact ZIP as 1 GiB
parts on a GitHub Release tagged `guest-<service>-<version>`. The JSON
release notes identify the successful run, artifact, full revision, byte
count, ZIP digest and digest of the attested checksum manifest. Keep the
original CI run, source commit, attestations and published assets available.
The importer fails closed if it can no longer verify the run. GitHub Releases
do not replace Borg recovery pairs.

Retry failed jobs in the original CI run. An existing published version must
match the commit, run and checksum manifest. Inspect any unpublished draft
before removing that draft and retrying. Never replace a published tag or asset.
Only versions built since mirroring began have persistent assets. Publish
a new version if an older Actions artifact has expired and there is no retained
image.
The GitHub-hosted build attests `SHA256SUMS`, covering the root, metadata,
release declaration, source revision and flake lock. The importer verifies
the attestation against the configured repository, exact build workflow,
main ref, full commit and Actions run. A missing or invalid proof blocks
publication, including when reusing a cached ZIP. Older artifact names are
ignored. Existing installed images remain available for recovery.
The importer writes `user.service.attested` with the full revision only
after successful publication. Protect Incus administrative access and
review changes to the release workflows as deployment authorizations.

The physical host enables `services.serviceDeployment.sync`. After enrollment,
`guest-image-sync.service` reconciles successful main CI releases. It
uses the configured unprivileged GitHub account and checkout. The host
records the upstream catalog in `/var/lib/incus-backup/releases.json` before
import. A discovered version can still fail verification or publication.
Only verified Incus images are eligible for deployment.
The workshop VM keeps sync disabled. To inspect or trigger a sync on the host:

```sh
sudo journalctl -u guest-image-sync.service
sudo deploy-guest sync prod
```

For an explicit import, use the numeric Actions run ID after `/runs/`. Include
the service when the run produced several releases. Both sync and explicit
imports require successful pushes to main through `ci.yml`. Build disposable
test fixtures locally with Nix. Publishing a different commit requires a new
guest version.

```sh
sudo deploy-guest import prod RUN_ID immich
```

The importer checks the workflow, Git version and full source revision, artifact
digest, release checksums and embedded revision before publication. It checks
the split image fingerprint and release identity under the lifecycle lock.
A conflicting fingerprint for an existing version fails. Importing identical
bytes again reuses the image. The highest verified version gets the only
managed alias, such as `immich-latest`. Import prints that alias or the full
fingerprint for an older release. Existing legacy aliases are left alone.

Review the image description in Incus before deployment. The CLI resolves an
alias to a fingerprint before approval. Use a full fingerprint to pin an exact
release across commands. Sync never creates or rotates an instance.

```sh
sudo deploy-guest create prod NAME IMAGE
```

The CLI provisions the declared volumes, initializes their markers and checks
health. Open the guest's **Terminal** in the Incus UI as root. From the host,
use `sudo incus --force-local exec NAME --project prod -- /run/current-system/sw/bin/bash -l`.

Follow the service guide for credential enrollment and health checks.
[T3 Code](t3code.md#enrollment-and-health) ·
[Immich](immich.md#provisioning-and-capacity) ·
[Paperless](paperless.md#provision-and-enroll) ·
[Nextcloud](nextcloud.md#provision-and-enroll) ·
[Home Assistant](home-assistant.md#deployment-and-mobile-app)

Each instance gets its own persistence and Tailscale identity based on its
instance name. Renaming an enrolled instance requires an identity and volume
migration. Use separate identities and volumes in the `test` project.

## Rotate the root

Build and import the next release as above. Production rotation automatically
runs a fresh, targeted off-host backup through `backup-guests-service@NAME.service`.
It requires a successful upload and Borg data verification, then checks the
completed journal against the same instance and volumes under the lifecycle lock.
You can submit rotations for different guests from separate SSH sessions.
Their planning can overlap, and the targeted backups and root changes wait for
the host-wide lock. The CLI prints phase timings. Follow the backup phases on
the host with `sudo journalctl -fu backup-guests-service@NAME.service -o short-monotonic`.
Missing backup configuration, backup failure, stale success, pending recovery or
a changed root identity prevents rotation. Other production services are not
captured by this targeted job. Disposable `test` services remain outside backups.

1. Upgrade to the latest verified release:
   ```sh
   sudo deploy upgrade t3-work
   ```
2. In the instance's Incus UI terminal, verify persisted credentials:
   ```sh
   enroll-service status
   ```
3. Verify the Tailscale identity and run the service's health and data checks.
4. Obtain a verified post-upgrade backup and retain the previous image and recovery snapshot throughout the rollback window.

The retained old image and verified backup form the recovery pair automatically;
there is no separate recovery-approval flag. Rotation validates the instance,
exclusive volumes, old image/revision and absence of instance snapshots. It stops gracefully, creates and verifies a non-expiring
snapshot of every owned persistence volume at that stopped application point,
rebuilds the root, starts the guest and checks application
health. It preserves declared canonical devices. No forced shutdown or
automatic data rollback occurs. A failed command leaves the shared durable lifecycle
marker; backups and further lifecycle work remain blocked. A backup failure before
the lifecycle starts leaves the root unchanged; any pending backup journal must
be reconciled before retrying.

Before backup, the host compares CPU, RAM, root quota and persistence placement/quotas
against the target image revision's `deployment.nix`. Review
`deploy upgrade NAME --plan` before approving a batch. Only `y` or `yes`
approves. Declining aborts before backup or shutdown. The host worker passes
`--yes-resources` to `deploy-guest upgrade` with the reviewed plan digest.
Backup, identity, topology and storage checks remain mandatory.

CPU counts and RAM limits can increase or decrease while the guest is stopped.
Root quotas can only grow; shrinking, missing/unlimited root quotas and CPU
pinning require separate operator work. Persistence quotas and placement use the
storage approval described below. The `fast` pool must cover requested root quota growth;
this is a point-in-time capacity check, not a reservation of future usage. Keep
headroom for snapshots, rebuilds and other services.

The approved plan and root identity are checked again under the lifecycle lock.
After verified backup, graceful shutdown and network isolation, the host
applies and verifies same-pool quotas before taking paired shutdown snapshots.
It then applies and verifies CPU, memory and root changes before rebuilding. The lifecycle marker records
the approved plan and each update's intent/completion. Partial failure retains
that marker; inspect the actual limits before resolving it. Increased quotas are
never automatically shrunk during recovery. Successful operations clear the marker
through the normal lifecycle supervisor.

The backup contract resumes the service before upload. The off-host recovery point
is therefore its recorded capture time; writes between that capture and the final
shutdown are preserved by the local pre-upgrade snapshot. Off-host restoration can
lose those writes. Restoring any recovery pair remains explicit because it also
discards subsequent writes. An isolated failure can roll back private writes
before network release. This restores CPU and memory limits and retains
approved storage resizes.

After a failure, inspect the guest, volumes, snapshots and marker before resolving
its exact ID. Repair the interrupted operation before starting another deployment:

```sh
sudo backup-guests resolve-lifecycle OPERATION_ID
```

## Declare and change storage

The image's exact source revision declares each owned volume independently:

```nix
volumes = {
  persist = { pool = "fast"; size = "32GiB"; };
  data = { pool = "fast"; size = "2TB"; backup = true; };
};
```

The host supplies `persist` even if the deployment omits `volumes`.
Its default size is 4 GiB. Both volumes default to `fast` and may use `bulk`. Sizes are positive integers with decimal or binary units;
`2TB` is 2,000,000,000,000 bytes, while `2TiB` is 2,199,023,255,552 bytes.
The guest must guard both mounts when both are declared. Volume names
are `NAME-persist` and `NAME-data`. Declare a size for optional `data`. Backup defaults
to true and only `data` may opt out under the [data policy](service-contract.md#upgrading-existing-data-volumes).
Production volumes are
independent filesystem volumes, never dependent on instance deletion.

Build and import the revision containing the new quota, then rotate:

```sh
sudo deploy upgrade NAME VERSION
```

Before asking one yes/no question, `upgrade` prints current/desired pools and
quotas, CPU/RAM/root changes and per-pool capacity. Keep 20% of the pool
free plus snapshot headroom per step of at least 64 MiB per volume or
5% of its logical referenced data, whichever is greater. No separate planning command
or copied approval token is required. Declining exits before backup or mutation.
Approval is bound internally to the reviewed instance/root, resources and volume
layout; drift requires rerunning the command and approving the updated changes.
Capacity is rechecked under the shared lifecycle lock.
Quota changes happen in place. The proposed quota must cover current
allocation including snapshots and migration headroom. Incus and ZFS must
also accept it. A manually approved pool change copies the stopped, fenced
filesystem including snapshots. Budget for the old and new volumes at once
and allow extra downtime for the copy. The host compares the ZFS snapshot
GUID and checks for changes to the replica before switching devices.
Historical snapshots stay on the original, renamed to the retained name
shown in the plan. Inspect it before explicit cleanup. The new shutdown
set records the approved pools and quotas, which survive a paired rollback.
Adding or removing roles and changing protection require separate migrations. External volumes remain outside the upgrade.

## Paired recovery

After resolving any failed lifecycle operation by its exact ID, select a complete
pre-upgrade recovery point. `backup-guests restore` displays its root/layout, capacity,
retained volume names and data-loss warning, then asks yes/no in the same command:

```sh
sudo backup-guests restore prod NAME PRE_UPGRADE_POINT
```

No separate plan or approval token is required. Declining exits before backup
or mutation. Recovery always requires approval, including when pools and quotas
are unchanged; `--yes-data-loss` explicitly approves noninteractive recovery.

Keep the last complete shutdown set until the next successful upgrade and
verified post-upgrade backup. Scheduled backups rotate independently. If the
accepted shutdown point cannot be cloned, an interactive restore can offer
its earlier Borg safety backup. The captures can differ.
The pinned image revision supplies the original service declaration. Borg
uses the pool recorded at capture for each protected volume. If a later
move changed pools, restore retains the newer volume on its current pool.
An unbacked disk stays in place. Borg restores
protected volumes only and requires existing unbacked data.

Local recovery requires matching recovery metadata on **every** owned volume, the
retained source image/revision, and a fresh verified production backup before
changing anything. It accepts a running or stopped guest. It copies the selected
snapshots using native ZFS copies and verifies same-pool clone origins. It keeps
the current volumes under retained names, restores canonical devices and their
recorded pools/quotas, rebuilds the matching root, and checks application health.
Same-pool recovery requires native ZFS clones and verifies their origin; it does
not require a second full allocation. Cross-pool recovery requires transfer space.
Later writes remain on the retained volumes; no failed upgrade automatically
rolls back data or deletes newer snapshots.

Incus/ZFS provides checksummed replication and copy-on-write clones; Borg archives
receive authenticated data verification. No separate content-hash database or
per-backup filesystem scan is introduced. The pairing information lives in the
existing Incus snapshot descriptions and instance configuration; interrupted
operations use the existing lifecycle journal. Off-host recovery when local
snapshots are unavailable uses the same `backup-guests restore` command with Borg credentials; see [recovery](restore.md).

The CLI supports guarded containers with `/persist` and optional `/data`.
VM deployment, arbitrary devices, and adding/removing persistence roles require
separate complete lifecycle support; they are refused. All volumes in a declared
service are handled together; this does not expand backup discovery to external
mounts or unattached storage.

## What is retained

Git contains the service definition (`guests/<kind>/deployment.nix`), package pins
and lock file. The build adds the source revision to the image metadata so even
identical roots from different commits have distinct fingerprints.

Inside the guest, `/persist` holds application configuration, databases, secrets,
Tailscale identity and the existing volume identity marker. `/data` holds
service-owned files and its volume identity marker. Only protected volume trees are
archived together. Backup-generated metadata is added beside them in the Borg
archive, not written into either guest volume: `manifest.json`,
`config/instance.yaml`, `config/expanded.yaml` and `config/volumes.json`. These
record the recovery point, root revision/image, devices, volume properties,
ownership mappings, external dependencies and native snapshot GUIDs.

Incus holds imported images, fingerprint, source revision/repository/kind properties,
instance configuration and devices. Each versioned image keeps its service, version
and short Git revision in the description. Older releases remain available by
fingerprint after the latest alias moves. Lack of an alias does not make an
image safe to delete:
retain the current and previous root images through the recovery window. Check
instances' `volatile.base_image`, their recorded `user.service.previous-image`,
and the paired backup/recovery snapshot before removing any image.
`user.service.revision` records the installed
root after rebuild even if boot/health fails, so explicit recovery can validate
its provenance. `volatile.base_image` identifies the current root. The instance
records the latest recovery point, verified off-host backup point and previous
fingerprint; each recovery snapshot's description records its paired source
revision, image, all volume roles/pools/quotas and verified backup point. Keep
these images, snapshots and retained source volumes until their recovery window
closes. Borg retention controls managed local snapshot cleanup through
`backup-guests prune`; ZFS dependencies are preserved and reported. Retained
volume heads and local images require reviewed cleanup.

The host caches downloaded ZIPs by SHA-256 under the root-only directory
`/var/cache/incus-backup/deploy-artifacts`. The cache evicts the oldest downloads
first to stay within 8 GiB. Download admission reserves 2 GiB of free space
on the destination filesystem. Allow additional space for extraction and Incus
import. If the ZIP size is unknown, exceeds the budget or cannot fit in the
cache, the importer uses its private staging directory under `/var/tmp`.
Normal completion or failure removes staged files. Inspect leftovers after
an interrupted command. Cached ZIPs are disposable. Each import still checks
the workflow, source commit, ZIP digest, file checksums and embedded revision.
The existing lifecycle/recovery journals remain necessary for interrupted work;
the backup archive's recovery manifest remains necessary for restoration.
Host backup journals, lifecycle failure records, Borg security state and backup
credentials live outside the service volumes and are excluded from service
archives. Keep Borg recovery credentials separately from the host's append-only
credential.

New verified service backups retain their exact immutable build image in a
separate encrypted image archive, allowing recovery after total host/storage loss.
Keep local current/previous images throughout the recovery window as well.
Keep source revisions independently: a source commit alone does
not guarantee that all upstream build inputs remain available.
Use `backup-guests restore prod` for reviewed paired root-and-data recovery;
see [restore](restore.md) for credentials, confirmation and recovery procedures.

## Remove a service

Run `sudo deploy-guest remove prod NAME` on the host. The command shows the
instance, every owned volume and local snapshot counts, then asks yes/no.
`--yes-data-loss` explicitly approves a noninteractive removal. Test-project
removal never uses production backup credentials or repositories.

Production removal uses the configured backup credentials. Under the lifecycle
lock it gracefully stops the service and captures a fresh backup of all owned
volumes and the exact immutable build image. The guest stays stopped through
upload and verification, preventing post-capture writes from being lost.
Only after verification and approval/identity revalidation does it delete the
guest, its canonical volumes and metadata-identified local recovery history.
ZFS holds and clones outside that removal set block the operation; owned clones
are removed before their origins. External storage and shared images remain.
Borg archives and backup journals remain available to `backup-guests restore`.

Failure before deletion preserves the stopped service and data. An interruption
during deletion leaves the existing lifecycle marker with the approved resource
inventory; inspect it, finish cleanup or recover from Borg, and resolve that
operation ID only after reconciling the state. Removal never force-stops a guest
or automatically clears an unsuccessful operation.
