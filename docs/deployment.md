# Deploy and rotate a guest

Run these commands as the operator **on the Incus host**. The host bundles
`deploy-guest`, `enroll-service`, `gh` and `backup-guests`. The CLI always uses
the local Incus socket and acquires the backup lifecycle lock automatically.
Agent credentials remain restricted to `test`; production is operator-only.

## Prepare the host once

The host uses the same enrollment module as guests. Its declaration verifies the
configured `/persist` filesystem; it does not pretend to belong to an Incus project.
GitHub credentials belong to `admin`, Tailscale state to root. Both persist across
root replacement. Enter credentials only at the native interactive prompts.

1. Enroll GitHub for artifact downloads and HTTPS Git access:
   ```sh
   sudo enroll-service enroll github
   ```
2. Enroll the host's Tailscale identity with `tag:incus-host` if not already enrolled:
   ```sh
   sudo enroll-service enroll tailscale
   ```
3. Check enrollment:
   ```sh
   sudo enroll-service status
   ```
4. If no checkout exists, clone into your persisted home as `admin`:
   ```sh
   git clone https://github.com/NicholasBehr/incus-lab.git /home/admin/incus-lab
   ```

Run Git commands as `admin`. An existing checkout must be readable by `admin` and
owned by that account; do not overwrite it. `deploy-guest` uses the configured
checkout regardless of the current directory. It reads the image's **exact Git
commit**, ignoring the checkout's branch and uncommitted files. GitHub access
needs repository contents and Actions artifact read permission.

## Build, import and create

Wait for the `main` CI check to pass, then start the build in GitHub:

1. Open **Actions → Build guest → Run workflow**.
2. Select branch `main` and the service to build (for example `t3code`), then
   start the workflow and wait for it to succeed.
3. Copy the numeric run ID from the run URL. It is the number after `/runs/`
   (not the job ID after `/job/`). On the Incus host, import the completed run:

   ```sh
   sudo deploy-guest import prod RUN_ID
   ```

The workflow verifies the exact source commit's CI result before building.
`deploy-guest import` confirms the run succeeded on `main`, identifies the
service from its artifact, fetches the exact source commit, checks the artifact
digest and embedded checksums and source revision, then imports it under the
lifecycle lock. The image description includes the service and short source
revision so it is identifiable in `incus image list`. Import prints a readable
alias such as `paperless-20261210T212231` on its final output line. The timestamp
is UTC, without a source hash suffix. This is the actual Incus image alias shown
in the UI's Alias column. Existing imported aliases are not renamed. Full
fingerprints remain in the diagnostic output and Incus metadata.

`create` and `rotate` accept a local alias or full fingerprint. An alias is
resolved once in the selected project before approval, backup or mutation. The
locked worker receives only that fingerprint and validates the same provenance
and retention rules as before. Moving an alias later cannot retarget an operation
already in progress. Remote-qualified references and partial fingerprints are
not resolved. If an import would reuse a service alias created in the same UTC
second, it refuses rather than overwriting it; retry after that second.

Use the alias to create a uniquely named instance:

1. Create an instance:
   ```sh
   sudo deploy-guest create prod t3-work t3code-20261210T212231
   ```
2. In the Incus UI, select project `prod`, open `t3-work`, and open its
   **Terminal** as root. Use this terminal for enrollment and health checks.
   Alternatively, open the guest shell from the host:
   ```sh
   sudo incus --force-local exec t3-work --project prod -- /run/current-system/sw/bin/bash -l
   ```
3. Enroll Tailscale (`tag:t3`):
   ```sh
   enroll-service enroll tailscale
   ```
4. Enroll Codex:
   ```sh
   enroll-service enroll codex
   ```
5. Enroll GitHub:
   ```sh
   enroll-service enroll github
   ```
6. Enroll a separately issued Incus certificate restricted to `test`:
   ```sh
   enroll-service enroll incus-test
   ```
7. Check provider state:
   ```sh
   enroll-service status
   ```
8. Check HTTPS serving:
    ```sh
    tailscale serve status
    ```
9. Exit the guest:
    ```sh
    exit
    ```

Open `https://t3-work.YOUR-TAILNET.ts.net`, pair using T3's current CLI procedure,
and verify a Codex file edit. Configure [backups](backup.md) and rehearse
[restore](restore.md) before relying on production data. See [T3 limits](t3code.md).

Use the same image for another name, for example `t3-personal`. Each instance gets
an independent `<name>-persist` volume and separately enrolled identities. Its
Incus name becomes its host and Tailscale hostname; all T3 instances use `tag:t3`.
Do not rename an enrolled instance without an explicit identity/volume migration.
For disposable testing, replace `prod` with `test` throughout and use separate
identities. Never attach production storage or credentials to a test instance.

## Rotate the root

Build and import the next release as above. Production rotation automatically
runs a fresh, targeted off-host backup through `backup-guests-service@NAME.service`.
It requires a successful upload and Borg data verification, then checks the
completed journal against the same instance and volumes under the lifecycle lock.
Missing backup configuration, backup failure, stale success, pending recovery or
a changed root identity prevents rotation. Other production services are not
captured by this targeted job. Disposable `test` services remain outside backups.

1. Rotate to the selected image alias (a full fingerprint is also accepted):
   ```sh
   sudo deploy-guest rotate prod t3-work t3code-20261211T083000
   ```
2. In the instance's Incus UI terminal, verify persisted credentials:
   ```sh
   enroll-service status
   ```
3. Verify the same Tailscale identity, browser access, workspace and a Codex edit.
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

Before backup, rotation compares CPU, RAM, root quota and persistence placement/quotas
against the target image revision's `deployment.nix`. A mismatch prints
current and requested values and asks `Apply these changes and rotate? [y/N]`.
Only `y` or `yes` approves; declining aborts before backup or shutdown. Without a
terminal, a mismatch fails unless the operator explicitly supplies
`--yes-resources` after the image reference. This flag approves the displayed
resource and storage changes;
it never bypasses backup, identity, topology or storage checks.

CPU counts and RAM limits can increase or decrease while the guest is stopped.
Root quotas can only grow; shrinking, missing/unlimited root quotas and CPU
pinning require separate operator work. Persistence quotas and placement use the
storage approval described below. The `fast` pool must cover requested root quota growth;
this is a point-in-time capacity check, not a reservation of future usage. Keep
headroom for snapshots, rebuilds and other services.

The approved plan and root identity are checked again under the lifecycle lock.
After verified backup, graceful shutdown and paired recovery snapshots, resource
changes are applied and read back before rebuilding. The lifecycle marker records
the approved plan and each update's intent/completion. Partial failure retains
that marker; inspect the actual limits before resolving it. Increased quotas are
never automatically shrunk during recovery. Successful operations clear the marker
through the normal lifecycle supervisor.

The backup contract resumes the service before upload. The off-host recovery point
is therefore its recorded capture time; writes between that capture and the final
shutdown are preserved by the local pre-upgrade snapshot. Off-host restoration can
lose those writes. Restoring any recovery pair remains explicit because it also
discards subsequent writes; a failed upgrade never triggers automatic restoration.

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
  persist-data = { pool = "fast"; size = "2TB"; };
};
```

`persist` is mandatory and stays on `fast`; `persist-data` is optional and may
use `fast` or `bulk`. Sizes are positive integers with decimal or binary units;
`2TB` is 2,000,000,000,000 bytes, while `2TiB` is 2,199,023,255,552 bytes.
The guest must guard both mounts when both are declared. Canonical active volume
names are always `NAME-persist` and `NAME-persist-data`. Production volumes are
independent filesystem volumes, never dependent on instance deletion.

Build and import the revision containing the new placement/quota, then rotate:

```sh
sudo deploy-guest rotate prod NAME NEW_IMAGE_FINGERPRINT
```

Before asking one yes/no question, `rotate` prints current/desired pools and
quotas, CPU/RAM/root changes, per-pool total/used/available bytes, and estimated
transfer space plus 64 MiB free headroom per pool. No separate planning command
or copied approval token is required. Declining exits before backup or mutation.
Approval is bound internally to the reviewed instance/root, resources and volume
layout; drift requires rerunning the command and approving the updated changes.
Capacity is rechecked under the shared lifecycle lock.
Cross-pool estimates use uncompressed logical allocation including snapshots;
they are estimates, not reservations against concurrent unrelated writes.
Creating empty filesystem volumes, in-place quota changes, and same-pool ZFS
clones do not require free space equal to their quotas. Shrinking below current
allocation including snapshots is refused. Incus/ZFS must also accept the quota.

Growth happens in place and creates no retained duplicate volume. Cross-pool
relocation copies the stopped volume and its snapshot history, checks the
replicated snapshot GUID and uses native `zfs diff` to verify the destination
head matches the quiesced source snapshot, then switches its device.
The temporary read-only verification mount must unmount successfully before
cutover. Failed copies remain unattached for inspection; after resolving the
failure, explicitly remove the reviewed failed destination before retrying.
The old source is renamed `NAME-ROLE-retained-OPERATION_ID`; it is unattached and
excluded from backup discovery. Keep it through verification/recovery, then
explicitly remove only the reviewed retained resources under the lifecycle lock.
The CLI never deletes retained volumes automatically. Temporary restore volumes
use `NAME-ROLE-restore-OPERATION_ID`; failures preserve them for inspection.

## Paired recovery

After resolving any failed lifecycle operation by its exact ID, select a complete
pre-upgrade recovery point. `recover` displays its root/layout, capacity,
retained volume names and data-loss warning, then asks yes/no in the same command:

```sh
sudo deploy-guest recover prod NAME PRE_UPGRADE_POINT
```

No separate plan or approval token is required. Declining exits before backup
or mutation. Recovery always requires approval, including when pools and quotas
are unchanged; `--yes-data-loss` explicitly approves noninteractive recovery.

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
snapshots are unavailable uses the same `recover` command with Borg credentials; see [recovery](restore.md).

The CLI supports guarded containers with `/persist` and optional `/persist-data`.
VM deployment, arbitrary devices, and adding/removing persistence roles require
separate complete lifecycle support; they are refused. All volumes in a declared
service are handled together; this does not expand backup discovery to external
mounts or unattached storage.

## Update the Incus host

Host updates use the reviewed NixOS configuration in this repository; they are
separate from importing a guest image. On the physical Incus host, check out the
reviewed commit in `/home/admin/incus-lab` as `admin`, then inspect the checkout
and host health before staging the new boot generation:

```sh
cd /home/admin/incus-lab
git status --short
git rev-parse HEAD
nix flake check --no-update-lock-file
sudo sbctl status
sudo zpool status
for esp in /boot /boot1 /boot2 /boot3; do findmnt --mountpoint "$esp"; done
sudo nixos-rebuild boot --flake path:/home/admin/incus-lab#incus-lab --no-update-lock-file
sudo sbctl verify
```

Reboot only after confirming Secure Boot, pool health, and all four ESPs are
healthy and the new bootloader generation was installed. Arrange guest shutdown
and have local console access available. After reboot, verify Secure Boot,
storage pools, Incus and Tailscale management, and denied LAN application access.
Keep the previous working signed generation until the host passes these checks.
See [host update procedures](updates.md) for prerequisites, failure recovery,
and the complete acceptance checklist. Do not run Disko during a routine host
update.

## What is retained

Git contains the service definition (`guests/<kind>/deployment.nix`), package pins
and lock file. The build adds the source revision to the image metadata so even
identical roots from different commits have distinct fingerprints.

Inside the guest, `/persist` holds application configuration, databases, secrets,
Tailscale identity and the existing volume identity marker. `/persist-data` holds
service-owned files and its volume identity marker. Both volume trees are
archived together. Backup-generated metadata is added beside them in the Borg
archive, not written into either guest volume: `manifest.json`,
`config/instance.yaml`, `config/expanded.yaml` and `config/volumes.json`. These
record the recovery point, root revision/image, devices, volume properties,
ownership mappings, external dependencies and native snapshot GUIDs.

Incus holds imported images, fingerprint, source revision/repository/kind properties,
instance configuration and devices. Each imported image keeps a service alias
containing its UTC creation timestamp, making image age
visible in `incus image list`. Age alone does not make an image safe to delete:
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

Downloads, workflow responses, checksums and evaluated service definitions live
only in a private temporary directory under `/var/tmp` and are removed on normal
success or failure. A killed process can leave temporary files to remove after
inspection. There is no separate deployment manifest or persistent artifact cache.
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
Use `deploy-guest recover prod` for reviewed paired root-and-data recovery;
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
Borg archives and backup journals remain available to `deploy-guest recover`.

Failure before deletion preserves the stopped service and data. An interruption
during deletion leaves the existing lifecycle marker with the approved resource
inventory; inspect it, finish cleanup or recover from Borg, and resolve that
operation ID only after reconciling the state. Removal never force-stops a guest
or automatically clears an unsuccessful operation.
