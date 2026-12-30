# Guarded host updates

Run `deploy host` on the trusted workstation for `incus-lab`. Keep an
independent console open. Check all four ESPs and local signing keys using
[host operations](host-operations.md). The updater never partitions disks.

The running system and every candidate must include the versioned
`/etc/incus-platform.json` host management manifest. Use the manual boot
procedure for the first upgrade from an older system. Machine identity,
host name, host management protocol, Secure Boot mode, NixOS state version,
Incus package and ZFS package act as compatibility checks. If a boundary
changes, review the database, pool, firmware and migration implications
separately. The tool cannot infer whether arbitrary activation code migrates
persistent data. Keep irreversible migrations out of temporary activations.

## Set up a new host

Complete console login and Tailscale enrollment. Set up the
[workstation profile](backup-console.md). Verify the machine ID at the
console and independently confirm both the SSH destination and host name.
Use `deploy host setup` to discover the latest verified release, or pin a
reviewed main revision explicitly as below. Check CI for that exact commit.

```sh
git fetch origin main
revision=$(git rev-parse --verify 'origin/main^{commit}')
deploy host doctor
deploy host setup "$revision"
deploy host generations
```

Compare the observed machine ID with `cat /etc/machine-id` at the host
console before confirming it. Setup saves the pin alongside the workstation
profile, by default at `~/.config/backup-admin/profile.json.machine-id`.
You can inspect `doctor`, `generations` and `pending` before setup. Host
changes require the pin. If the identity changes unexpectedly, stop and
investigate. After verified [host replacement](backup-host-recovery.md),
archive the old pin separately and repeat setup.

Host preflight summarizes healthy guest protection and identifies whether
it checked remote metadata or local evidence. A failed check still shows
diagnostics. Run `backup doctor` for the complete remote report or
`backup health` for local deadlines. Neither reads back all archive data.

Setup checks the workstation backup identities, enrolls GitHub on the host
and creates or reuses the persistent admin checkout. An existing checkout
must be clean and use the canonical HTTPS origin. It ends on the reviewed
detached commit. Preserve local branches and edits separately. GitHub
access must be limited to the repository and artifact reads. Keep vault access
and the Storage Box administrator key off-host.

Backup timers follow the selected Nix configuration. Setup does not enable
them. Verify enrollment, recovery and the expected backup policies before
enabling scheduled capture in a reviewed configuration.

## Release trust

The [host workflow](../.github/workflows/build-host.yml) signs one
`hosts.json` catalog per successful main push in release `host-$GITHUB_SHA`.
Every host type has a NixOS system path and an ISO output path, each
covered by its own CI check. The profiles map records every embedded
target closure. Select the actual disk profile before installation or
activation. Gateway SATA and VirtIO targets differ, so the default SATA
path alone cannot authorize a VirtIO upgrade. The signing job consumes checked paths directly.
The installation media are Nix outputs. The release contains the signed
references, so obtaining the ISO requires Nix and the pinned source or a
trusted cache. Each ISO contains the target system and Disko scripts.
Booting it grants root console access and starts no disk operation.

Verify the catalog against the repository, main source revision, signer
`.github/workflows/build-host.yml` and the successful CI run before use.
From a clean checkout of that exact revision with the verified catalog
outside the checkout, select `incus-lab` or `gateway`.

```sh
set -eu
host=gateway
catalog=/path/to/verified/hosts.json
revision=$(git rev-parse HEAD)
expected=$(jq -er --arg revision "$revision" --arg host "$host" \
  'select(.schema == 1 and .revision == $revision) | .hosts[$host].iso' "$catalog")
drv=$(nix path-info --derivation --no-update-lock-file "path:.#$host-iso")
test "$(nix-store -q --outputs "$drv")" = "$expected"
nix-store --realise --option max-jobs 1 --option cores 1 --add-root "$PWD/result-$host" "$drv"
ls "result-$host/iso/"
```

Use the [gateway console procedure](gateway.md#local-builds-and-recovery-iso)
or the [Incus hardware and key preparation procedure](installation.md).
The Incus medium is a recovery aid with the physical target embedded.
Keep using the documented provisioned environment for initial Incus setup
until the complete firmware and disk sequence passes hardware acceptance.

Existing Incus clients also require the two-field `host.json` containing
the revision and Incus system path. CI generates that signed projection
from the same catalog, including on unchanged main pushes. The existing
updater is still specific to the Incus host.

The host runs GitHub CLI
as `admin` and verifies the attestation against the repository, source
revision, workflow and run. Grant the GitHub
client read access to Actions, contents and attestations. Keep it enrolled
for scheduled runs. If a release is missing or unverifiable, investigate
the publication job and GitHub authentication.

The updater builds a clean checkout of that commit outside the persistent
admin directory, checks main ancestry and requires the resulting Nix store
path to match the attested path. Omit the revision to discover the latest
successful main release. When building a discovered release, the checked-out
commit must still be the fetched main tip. An identical running store path
needs no activation, even if the host has no embedded Git revision.
Setup and upgrade checks cache a display label when the attested system
path exactly matches the running system. This lets `deploy host generations`
identify a manually installed system. The label records a matching release,
which can share a store path with another commit. Upgrades always verify
the release independently.

During automatic release discovery the CLI also checks the newest main
push. If a newer run is pending, running or unsuccessful, the CLI shows its
revision and Actions link. Retry `deploy host upgrade --plan` when CI
succeeds. A failure to fetch this extra status leaves verification of the
last successful release in place.

## Automatic upgrades

The host needs both `lab.incusHost.scheduled` and `lab.incusHost.automaticHost`.
The lab enables both. The independent `automaticGuests` setting
defaults to true. Check the effective host policy with
`deploy host pending`. To pause future automatic guest and host
upgrades, run `deploy host pause`. Check `deploy status` and `deploy host
pending`. Run `deploy host resume` and approve the overnight reboot policy
when ready. The shared pause marker persists across switches and reboots. Pausing leaves scheduled backups enabled and does not
cancel work already in progress.

Only a complete night batch can start an automatic host change. Every
production service must have a fresh, verified recovery point, including
any post-upgrade capture from that batch. Running and stopped guests both
qualify. The system service builds the candidate before taking the lifecycle
lock. Under that lock the backup runner rechecks the entire fleet and
consumes a single-use receipt that expires after two hours. Changed identity,
missing coverage, incompatible platforms and unfamiliar dry-activation
output defer the change for review. A merge into main can authorize a
production deployment once CI and release publication succeed. Review
activation scripts and migration consequences before merging.

For a compatible live change the updater tests the new system, checks host
health, selects it for boot and verifies the running and selected profiles.
It leaves the guests running. The recognized live preview permits the
configuration activation and a D-Bus broker reload. Boot changes may also
cycle the kernel module loader. For those changes the updater selects the
new generation and requests a normal reboot after releasing the lifecycle
lock. Incus handles shutdown and startup using its own guest policies.
Expect downtime, including loss of any console inside a guest. No operator
session is needed to finish the update.

After startup `incus-host-resume.service` checks the boot identity and
target, validates storage, Incus, networking and timers, and compares guest
identities and disks. Changes in run state and failed application checks
appear as warnings in the journal and the completed operation record.
Application health alone does not gate a backed-up host upgrade or trigger
a guest rollback. Check affected applications separately.

Live upgrades share the pending record at
`/var/lib/incus-backup/host/pending.json`. Scheduled reboot operations use
`/var/lib/incus-backup/host/automatic.json` across boots. Inspect
`deploy host pending` and the journal before repairing the system.
Reconcile any lifecycle marker as described below. Restore a consistent
running and selected generation at the console, then use
`deploy host confirm "$id"` for the target or
`deploy host expire "$id"` for the previous system. Both commands
verify the chosen generation and guest identities again before clearing
the pending operation. Never remove a marker to bypass these checks.

## Plan and activate manually

```sh
deploy host pending
deploy host upgrade --plan
deploy host upgrade "$revision"
```

The plan runs a NixOS dry activation for a changed target. Pin the full
revision shown in the preview when applying it. Check the printed system
paths, changes, affected guests and downtime. Leave room for the
closure and previous generations. The free-space floors are 2 GiB each on
/nix and /persist and 64 MiB per boot mount.

Applying a plan requires fresh approval. A transient host unit acquires
the backup lifecycle lock, checks the running generation and guest
identities, and rechecks storage, timers and backup freshness. Active
backup and sync jobs can block the update. Avoid starting new jobs until
the change is confirmed.

**Compatible live upgrades.** Both scheduled and operator-initiated
upgrades recheck the preview under lock. The worker verifies the running
system, previous boot selection, Incus guest identities, run states, disks,
host health and local backup evidence twice, 15 seconds apart. It selects
the candidate for boot and verifies again. A failure triggers an attempt
to restore the previous system, including boot selection if necessary.
A failed operation keeps its exclusion for inspection, even when the
previous system was restored. Inspect the journal and resolve the matching
lifecycle marker after reconciliation, then use `deploy host expire "$id"`
on the previous generation.

A local check cannot prove a new SSH session from your workstation will
succeed. Changes to recognized administrative access files or unfamiliar
activation output defer scheduled upgrades and require independent
confirmation for manual live switches. To request that check explicitly,
use `deploy host upgrade --trial --plan`, then
`deploy host upgrade "$revision" --trial`. Manual live rollbacks always
require independent confirmation. During a recognized host transition,
`deploy status` shows the hold alongside local protection. Backup health
remains unavailable to outside callers until the exclusion ends.

**Independent userspace trial.** The running generation changes temporarily. The
previous generation remains selected for boot. Keep the operation ID.
Open a fresh workstation connection and check SSH, sudo, applications and
network isolation. Confirm within five minutes of the start of activation.
The command rechecks host health before selecting the new generation for
boot. To abandon the trial explicitly use `expire` in place of `confirm`.

```sh
deploy host pending
deploy host confirm "$id"
```

A dropped SSH connection leaves the local worker running. An unconfirmed
trial or failed activation triggers an attempted return to the old system.
The deadline and timer depend on the host and worker continuing to run.
Power loss, a hung activation or loss of the worker can require console
repair. Inspect the lifecycle marker after an automatic rollback.

**Boot changes.** Changes to the kernel, initrd, kernel arguments, firmware
or kernel modules select a generation for the next boot. Arrange application
downtime and check console access before rebooting. An unrelated reboot will
also select the staged generation. No userspace trial timer survives reboot.

```sh
deploy host reboot "$id"
# Reconnect and inspect guest and backup state after startup.
deploy status
backup doctor
deploy host confirm "$id"
```

If the boot fails, select the previously working generation at the console.
Check mount identities, profiles, Incus and guest health. After reconciling
any lifecycle marker, use `deploy host expire "$id"` to reselect
the previous generation when it is running. Never approve a mismatched host,
guest identity or volume. For an incompatible generation, follow the
[manual recovery procedure](host-operations.md#recover-the-host).

## Review and recover

```sh
deploy host generations
deploy host rollback "$generation" --plan
deploy host rollback "$generation"
```

A generation number identifies an existing local Nix system. Use the same
trial or staged-boot procedure as for an upgrade. Host rollback leaves
persistent writes in place. For guest data recovery, use a paired guest
image and volume backup.

Pending state and completed records live in
`/var/lib/incus-backup/host`. Inspect `deploy host pending` and the
unit shown there. On the host, review `journalctl -u "incus-host-$id"`,
`/var/lib/incus-backup/journals/.lifecycle`, current and boot profiles, and
guest state. The host operation ID and backup lifecycle ID are distinct.
Resolve an interrupted lifecycle only after repair and inspection with
`sudo backup-guests resolve-lifecycle "$lifecycle_id"`. Acknowledgment does
not repair a machine. Recheck the pending host operation and backup health
before resuming scheduled work.

## Rehearse manual activation

Use a fresh disposable test VM following the synthetic host procedure in
[backup testing](backup-testing.md). Build the `east`, `trial` and `boot`
generations separately, changing the variant in this example for each build.

```sh
drv=$(nix eval --impure --raw --expr "(import ./tests/fleet-host.nix {
  backupLab = (builtins.getFlake \"path:$PWD\").nixosConfigurations.backup-lab;
  variant = \"east\";
}).drvPath")
nix-store --realise --option max-jobs 1 --option cores 1 "$drv"
```

Boot `east`, run `bash tests/fleet-prep.sh` inside the empty fixture and
check the synthetic storage mounts. These emulate the host health checks.
Register `trial` and `boot` as system generations and reselect `east`
before running `bash tests/fleet-activation.sh`. The script leaves a staged
boot for explicit reboot and confirmation from a fresh session. After
confirming boot, use the isolated variant to test loss of SSH without
confirmation and the failed variant to test an activation error. Inspect
the lifecycle marker and selected generation after each fault. The rescue
variant deliberately boots to emergency mode. Use only with independent
console access and a known previous boot entry.

For a separate live acceptance test start from the clean empty `east`
fixture and build `failedlive` as well. Run `bash tests/fleet-live.sh "$TRIAL"`
then `bash tests/fleet-live.sh "$FAILEDLIVE"`. The latter injects a failed
activation and verifies the restored profiles and durable failure marker.
Discard that fixture before continuing.

## Rehearse automatic activation

To test preflight reporting separately, boot a fresh `east` fixture and
run `tests/fleet-prep.sh`. Follow the [backup testing](backup-testing.md)
steps for `hostlab-setup.sh` and `hostlab-instances.py`, then run
`bash tests/fleet-preflight.sh` before changing the three synthetic guests.
It checks remote and local summaries, full reports, JSON and failure
diagnostics during a lifecycle exclusion.

Prepare a separate, empty `east` fixture as described above. Keep
the `trial` and `boot` systems available locally. Skip the manual
activation script. Run the
[automatic guest tests](backup-testing.md#automatic-guest-upgrade-acceptance)
including `stopped-proof`. A stub records the dispatched batch
without contacting GitHub. Supply the two synthetic store paths in
`TRIAL` and `BOOT` and run inside that VM only.

```sh
bash tests/fleet-automatic.sh "$TRIAL"
python3 tests/hostlab-deploy.py stopped-proof
bash tests/fleet-automatic.sh "$BOOT"
```

Each invocation rejects a stale receipt, consumes a fresh one and checks
the generation, guest run states and autostart configuration. The boot
case stages a reboot. Reboot the disposable machine, inspect
`journalctl -b -u incus-host-resume.service` and verify the printed
operation ID has a confirmed record in `/var/lib/incus-backup/host`.
Confirm the automatic marker is gone and inspect any guest warnings.
