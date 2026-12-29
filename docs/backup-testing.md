# Disposable NixOS backup host lab

The outer Incus `test` project runs a disposable NixOS VM containing this
repository's `tests/backup-lab-host.nix` configuration. Its inner `prod` workloads and
Borg credentials are entirely synthetic. Loop-backed ZFS pools (`fast` 8 GiB,
`bulk` 4 GiB) sit on the VM's ext4 disk. The nested bridge uses `10.78.0.0/24`,
separate from the outer `10.77.0.0/24` network. No production access is needed.

The lab declares the same backup module as production, with synthetic credential
paths and repository URL. All three timers are
excluded from `timers.target`; tests start units explicitly. The marker in `/etc` identifies this disposable
host, and privileged test scripts refuse to run without it.

## Rust operator checks

The Cargo workspace in `packages` shares one lock file for the host and
workstation. The `service-manager` crate builds the Linux gateway, relay,
enrollment handler, BBR connector and Borg supervisor with the `host` feature.
The workstation package enables `workstation` for the interactive consoles,
1Password access, signed authorization, maintenance and recovery. Both use
the same command grammar and canonical version-one messages. Existing profiles,
receipts and evidence stay in place. A host restart still requires the
persistent journals and explicit resolution of interrupted lifecycle work.

The remaining Python runtime adapters call the pinned Borg 1.4.5 API to
preload the archiver, inspect manifests and chunks, or carry out a mutation
under a Borg repository lock. Test fixtures use an independent implementation
of the signing format to catch drift between the two Rust endpoints.

Run each check separately on Linux before the nested drill.

```sh
set -eu
for check in service-manager service-manager-clippy backup-admin backup-operator backup-guests deploy-guest; do
  nix build --no-link --max-jobs 1 --cores 1 "path:.#checks.x86_64-linux.$check"
done
```

`backup-admin` includes a local encrypted recovery and compaction rehearsal.
`backup-operator` drives the installed commands through a pseudo-terminal
with a synthetic vault and an encrypted signup receiver. Neither check
contacts a hosted provider. Use the nested lab below for lifecycle changes.

## Bootstrap

From a committed checkout, using a remote restricted to the outer test project:

```sh
hostlab=codex-nixos-hostlab
incus launch images:nixos/26.11 "lab-test:$hostlab" --vm --project test \
  -c limits.cpu=2 -c limits.memory=4GiB -c security.nesting=true \
  -d root,size=40GiB
git archive HEAD | gzip >/tmp/incus-lab-source.tar.gz
incus file push /tmp/incus-lab-source.tar.gz "lab-test:$hostlab/root/source.tar.gz" --project test
incus exec "lab-test:$hostlab" --project test -- sh -lec '
  mkdir -p /root/incus-lab
  tar -xzf /root/source.tar.gz -C /root/incus-lab
  cd /root/incus-lab
  nixos-rebuild boot --install-bootloader --flake .#backup-lab \
    --option experimental-features "nix-command flakes"
'
incus restart "lab-test:$hostlab" --project test --timeout 120
```

Reboot before relying on Incus preseed: the public image's running kernel may
not have the ZFS module required by the rebuilt system. Check `hostname`,
`systemctl is-active incus incus-preseed`, `zpool list`, and `incus project list`.
Use additional VM memory if permitted by the test-project quota; do not change
that quota or request production access to make a test fit.

Inside the VM, import Debian fixtures, record their immutable fingerprints,
and provision the synthetic SSH repository and base workloads:

```sh
incus image copy images:debian/13 local: --target-project prod --alias hostlab-container
incus image copy images:debian/13 local: --target-project prod --alias hostlab-vm --vm
cimage=$(incus image list --project prod --format json | jq -r '.[] | select(any(.aliases[]; .name == "hostlab-container")) | .fingerprint')
vimage=$(incus image list --project prod --format json | jq -r '.[] | select(any(.aliases[]; .name == "hostlab-vm")) | .fingerprint')
cd /root/incus-lab
bash tests/hostlab-setup.sh "$cimage"
cargo build --locked --manifest-path packages/backup-guests/Cargo.toml --examples
runner=$(systemctl show backup-guests.service -p ExecStart --value | sed -n 's/.*path=\([^ ;]*\).*/\1/p')
capture=/root/incus-lab/packages/backup-guests/target/debug/examples/capture-hostlab
```

Setup refuses existing instances or credentials. It creates `hostlab-app` and
`hostlab-db` with fast/bulk volumes, `hostlab-stopped` with fast/fast volumes,
and `borg-server` in nested test at `10.78.0.3`. Setup pins the server key by reading it
through Incus, generates disposable SSH keys, forces append-only access for the
backup key and a synthetic full-access bootstrap key, and initializes
an encrypted repository. The scheduled maintenance unit uses only the
append-only key to prune; the synthetic full-access key is reserved for test
repository setup, cleanup and compaction assertions. No 1Password or production
secrets are needed.

## Acceptance commands

For a read-only performance comparison after setup, put both Nix builds in
the disposable VM and run the following from its checkout. Use the packaged
executables so each build has its matching Borg adapters.

```sh
python3 tests/hostlab-backup-benchmark.py "$baseline" "$candidate" --rounds 3
```

The benchmark alternates execution order, compares output and reports median
wall time. It ignores changing pool usage in the plan and checks that the
history stays unchanged. Run it separately from capture and maintenance.
To time a real capture, run each build with `run --yes` after the first image
upload and compare the same guest states and volumes. Each run adds new
recovery points. Compare first uploads separately from reuse of retained images.

For lifecycle, interrupted uploads and maintenance, use a fresh disposable lab
after setup. Run one initial `run --yes` to seed all three services if needed.
The following commands change guest state, journals and archives. The setup
script mounts a private tmpfs on an empty `/persist` and installs a synthetic
recovery configuration using only the lab's append-only credentials.

```sh
bash tests/hostlab-benchmark-recovery.sh
python3 tests/hostlab-maintenance-benchmark.py "$baseline" "$candidate" \
  "$capture" packages/backup-guests/target/debug/examples/interrupt-archive-hostlab --rounds 3
```

The harness compares recovery exports in memory over a private terminal,
exercises lifecycle failures and replays an interrupted archive commit.
Each timed maintenance sequence uses a new encrypted SSH repository with
three points per service and one shared image. It checks surviving archive
IDs after each mutation and runs Borg's full data check after compaction.
Repository setup and these independent assertions are outside the timings.
Discard the outer VM after testing to remove all synthetic state.

### Scale and latency

On a fresh disposable lab after setup, the following adds nine containers
with independent ZFS volumes. Together with the original services, five
guests run and seven stay stopped. Alternate the order of the two binaries
on subsequent runs, recording completed archives and checking guest states.

```sh
"$runner" with-lock -- bash tests/hostlab-scale-guests.sh "$cimage"
time "$baseline" run --yes
time "$candidate" run --yes
```

The history fixture uses a **separate** encrypted repository on the synthetic
SSH server. Seed it once. It contains 16 synthetic series of 12 points each
derived from one real capture and sharing its retained image. The second
fixture adds 30,000 empty files under a different directory name at each
of eight points. A third fixture creates 256 points and 16 distinct tiny
synthetic image artifacts to exercise image batching and an inventory
spanning multiple responses. These fixtures measure metadata latency and
do not simulate bulk transfer. Use the candidate's packaged create adapter so
both readers see the same archives with manifest references. Omit
`--creator "$creator"` on a fresh lab to measure legacy archives.

```sh
package=$(dirname "$(dirname "$(readlink -f "$candidate")")")
creator=$(nix-store -qR "$package" | grep -- '-backup-guests-borg-create$')
test -x "$creator"
python3 tests/hostlab-seed-history.py "$baseline" --creator "$creator"
python3 tests/hostlab-seed-history.py "$baseline" --creator "$creator" --dense
python3 tests/hostlab-seed-history.py "$baseline" --creator "$creator" --images
bash tests/hostlab-wan-benchmark.sh "$baseline" "$candidate"
bash tests/hostlab-wan-benchmark.sh "$baseline" "$candidate" --dense
bash tests/hostlab-wan-benchmark.sh "$baseline" "$candidate" --images
```

The benchmark adds 40 ms in each direction only on the nested Borg server's
interface pair, checks the measured round trip and compares command output.
Run it alone. Its exit trap removes the delay queues. Discard the outer lab
if a hard interruption prevents cleanup.

### Recovery and failure tests

Run these **serially** inside the VM. Finish Nix image builds before deleting
or rebuilding guest roots: a concurrent sandboxed build can retain mount
references and make ZFS root deletion report `dataset is busy`.

```sh
bash tests/borg-ssh-access.sh 10.78.0.3 /root/borg-backup-key /root/borg-hostlab-key /root/borg-known-hosts
bash tests/hostlab-discovery.sh "$runner" "$cimage"
bash tests/hostlab-outage.sh
bash tests/hostlab-cleanup.sh
bash tests/hostlab-crash.sh "$runner" "$capture"
bash tests/hostlab-backend-failures.sh "$runner"
bash tests/hostlab-upload-interruption.sh
bash tests/hostlab-commit-interruption.sh "$capture" packages/backup-guests/target/debug/examples/interrupt-archive-hostlab
bash tests/hostlab-full-restore.sh container "$cimage" tests/guest-storage-probe.py
bash tests/hostlab-full-restore.sh virtual-machine "$vimage" tests/guest-storage-probe.py
python3 tests/hostlab-backup-removal.py "$runner"
python3 tests/hostlab-backup-cli.py "$runner"
bash tests/hostlab-timers.sh
bash tests/hostlab-reboot.sh prepare "$capture"
```

Then gracefully reboot the **outer lab VM** from the client and run
`bash /root/incus-lab/tests/hostlab-reboot.sh verify unused` inside it.
The reboot test compares boot IDs and requires the same complete journal to
be replayed. Keep build/command logs outside fixture directories for review.

The full-restore test creates a fresh container or VM, tests SQLite WAL,
locking, mmap, fsync, ownership, permissions, ACLs, xattrs, hard links, sparse
files and identity, backs it up, applies an incompatible schema change, deletes
its original instance and volumes, and recovers onto fresh fast/fast volumes.
Set `KEEP_FAILED_FIXTURE=1` to preserve a failing fixture for inspection; remove
only that identified fixture before retrying. The VM's exact persistence device
paths are declared in the lab's exclusive VirtioFS mmap allowlist. External
mounts are excluded from that opt-in and from archive contents.

The crash suite injects termination before/after stop, after each snapshot and
before/after restart; it checks partial-point refusal and explicit abandonment,
complete-point replay, inherited locking, and durable lifecycle reconciliation.
The upload test kills an actual rate-limited upload and requires replay of the
same point. Timers receive temporary short triggers, then their original
configuration is restored. Retention integration tests cover similarly named
historical services and other-host/project exclusion. Append-only SSH tests
check retained segments and denied repository deletion, not a false assumption
that logical archive deletion is impossible.

The backup-removal fixture runs after both full-restore rehearsals. It deletes
the removed VM's historical points and exclusive image using the configured
append-only key, and tests live-service history removal without stopping the
guest or disabling future capture. It checks declined/nonterminal/scope refusal,
approval drift, durable failure evidence and inspected reconciliation. Shared
images and unrelated histories survive. Committed server segments remain intact
until a separate full-access compaction; retained archives are verified afterward.

## Built reference images

Build `reference-container-image`, `reference-container-metadata`,
`reference-vm-image` and `reference-vm-metadata` from the flake. Record their
`SHA256SUMS`, retain `source-revision.txt` and `flake.lock`, then import into the
nested test project:

```sh
incus image import CONTAINER_METADATA.tar.xz CONTAINER_ROOTFS.tar.xz \
  --project test --alias hostlab-reference-container
incus image import VM_METADATA.tar.xz VM_ROOTFS.qcow2 \
  --project test --alias hostlab-reference-vm
bash tests/hostlab-reference-images.sh "$runner" \
  hostlab-reference-container hostlab-reference-vm
```

This checks the actual image's mount guards, loopback workload and persistence
across rebuild under the lifecycle wrapper. It also checks that instance
snapshots block rebuild while independent custom-volume snapshots do not.
These images use test identities and are examples, not production services.
Production uses the same pinned-artifact promotion procedure with a separately
declared service image; agents never need production read credentials.

## Cleanup and scope

The synthetic container and VirtioFS VM recovery, lifecycle interruption and
built-reference-image tests passed in the nested lab on 2026-12-07. This is
historical evidence, not certification of future revisions. Run the relevant
suite after storage, lifecycle or backup changes. Tailscale identities and
workload migrations need separate disposable acceptance.

Failed journals remain for inspection. Export needed logs, then delete only
the task-owned outer test VM to discard the lab and its synthetic credentials.

## Immich recovery

Use a fresh outer test VM with 6 GiB RAM, four CPUs and a 96 GiB root.
Build the Immich container metadata and rootfs from the same checkout and
copy both files into the VM. Inside the marked lab, grow the disposable
loop-backed pool with `incus storage set fast size=32GiB` before running
`hostlab-setup.sh` as above. From the checkout inside the VM run

```sh
bash tests/hostlab-immich.sh /root/metadata.tar.xz /root/rootfs.tar.xz
```

The script uses an isolated Git revision, two 4 GiB ZFS volumes and a
synthetic Immich library. Its image metadata installs a software transcoding
override for the nested VM. The application rootfs is unchanged. Test Quick
Sync separately in an outer [Immich test container](immich.md#acceptance-tests).

After a clean shutdown backup, a recovery plan and an independent SHA-256
comparison of every archived media volume file, the script deletes the
fixture instance, both volumes and its local image. It restores the archived
image and volumes with `backup-guests restore`, checks the media hashes,
repeats the application tests, checks the new backup and runs
`borg check --verify-data`. Immich rewrites each `.immich` storage probe on
startup. The test checks its timestamp format after boot. All probes remain
in the backup. Discard the outer VM after inspecting the results.

## Interactive restore CLI acceptance

Build `deploy-guest` from the same checkout and copy its closure into the
marked disposable host. Use that package's `backup-guests` for the backup unit and
`backup-guests-service@` template as well, so new captures include image escrow and
structured configuration. After `hostlab-setup.sh`, run:

```sh
# Optionally set HOSTLAB_RESTORE_BASELINE to an older packaged deploy-guest
# executable with recover support to compare list and plan at 80 ms RTT,
# then repeat a container restore with each binary at normal lab latency.
python3 tests/service-restore-live.py SERVICE_DEPLOY_PACKAGE "$cimage" "$vimage" tests/guest-storage-probe.py
```

This uses a private synthetic Git repository and recovery credentials from the
existing synthetic lab. It initializes a fresh encrypted `restore-cli-*` repository
and points only its two fixture backup units at that repository. It creates
separate immutable fixture images and pinned container/VM deployment definitions. It checks final backup and removal of container/VM services and their fenced
retained originals, reconstruction after deletion, catalog discovery, interactive
selection, plan-only inspection, refusal without terminal approval, cancellation,
configuration drift after approval, a verified pre-restore backup, rollback into
fresh volumes, import of the exact missing image from Borg, and reconstruction
after losing the instance, its canonical volumes and its local image.

The container uses an isolated idmap; its fresh instance must receive a different
host mapping. The test verifies SQLite integrity and records, ACLs (including a
named user), xattrs, ownership, hard links, sparse files, mmap contents and identity.
The VM must use the host's exact named exclusive VirtioFS devices. Both retain
their stopped, network-fenced originals and complete a new post-restore backup.
Finally, a copy failure leaves a stopped destination and a durable lifecycle
marker that blocks new captures. The failed fixture is deliberately retained for
inspection; export the log and discard this task's outer lab VM. Do not resolve
that marker simply to run another test.

The schema 2 CLI suite passed on 2026-12-11 using the packaged binaries in a
fresh encrypted synthetic repository: container and VirtioFS VM rollback,
recreation after instance/volume/image loss, and failed-copy blocking. Container
recovery used different isolated idmaps. This is historical evidence; rerun the
suite after changing recovery behavior.

The CLI fixture validates read-only scoped plans, terminal and unattended approval,
source/repository drift refusal, production-only discovery, metadata versus payload
verification, exact service retention, and configured append-only credential use.

## Independent repository pilot

Run the following last in a disposable nested host after the shared repository
tests. It changes the synthetic image metadata and installs temporary pilot
configuration in the lab. It requires Git on PATH, the packaged candidate
runner, the fixtures from hostlab-setup and no existing deployment configuration.
The test uses a pseudo-terminal for the escrow confirmation. It does not
contact 1Password or a hosted storage account.

```sh
cd /root/incus-lab
python3 tests/hostlab-instances.py "$runner"
export HOSTLAB_INSTANCE_RUNNER="$runner"
bash tests/hostlab-full-restore.sh container "$cimage" tests/guest-storage-probe.py
bash tests/hostlab-full-restore.sh virtual-machine "$vimage" tests/guest-storage-probe.py
```

The first test expects three instances of one synthetic service, generates
three independent credentials and checks the host pin, repository IDs,
encrypted key exports, scheduled capture, duplicate suppression, lifecycle
protection, logical pruning and full verification. The two restore tests
provision additional independent repositories, retrieve their data with
Borg, replace the fixtures, relocate storage and check database contents,
ownership, xattrs, ACLs and excluded paths. This exercises recovery from real
ZFS snapshots and Borg archives. It does not exercise the entire interactive
restore command on a blank host. Dispose of the outer VM after these tests.

### Bounded Hetzner measurement

In a disposable VM with per-socket BBR, Borg 1.4.5 and zstd level 3, the first
synthetic payload was 96 MiB. Adding a 1 MiB file required 1.05 MB of
deduplicated uploads. A third capture added 128 random 64 KiB files, for 105
MiB total. With the second archive as the verified baseline, three pairs of
independent reader sessions gave the following results.

| Third capture | Full read | Incremental |
| --- | ---: | ---: |
| Median wall time | 3.081 s | 1.745 s |
| Median VM network receive delta | 110.80 MB | 8.48 MB |
| Volume data read | 105 MiB | 8 MiB |

These measurements cover the reader adapter and SSH setup. They exclude
guest downtime, image escrow, retention and large repository index costs.
They do not establish multi-terabyte throughput or server access restrictions.

## Hetzner append-only acceptance

On 2026-12-21, an ephemeral Incus test container used Borg 1.4.5 with
Hetzner's `borg-1.4` server reporting 1.4.4. The dedicated test account
had a separate unrestricted maintenance login. Two new Ed25519 keys each
had one [forced command](backup-instances.md#credentials-and-enrollment)
with a different exact repository path under an isolated temporary directory.
Both repository configurations used the ordinary writable default. The
restriction was imposed by the SSH key on the server.

| Check | Observed result |
| --- | --- |
| Initialization and writes | Each restricted key initialized its own encrypted repository and created archives. |
| Cross-repository access | Both directions returned a repository path denial with the destination passphrase available. |
| Direct file access | SSH ran Borg instead of reading a canary. Legacy SCP reads and SFTP reads and writes failed on port 23. Port 22 denied both keys after independent host key verification. |
| Logical retention | Keeping the latest archive removed the old archive from the listing. |
| Restricted compaction | Exit status was zero. All 14 existing segments stayed byte-identical. Three small segments were added. |
| Recovery | An unrestricted download **after** restricted compaction was rolled back on an isolated local copy. The exported key was imported with fresh client state. Both original archive IDs matched, full verification passed and both extracted payloads matched byte for byte. |
| Maintenance compaction | After recovery, the unrestricted key reclaimed 8.39 MB. The surviving archive and the other repository's archive still extracted correctly. |
| Cleanup | The SSH authorization file was restored byte for byte with its original mode. Both new keys were rejected. The temporary directory was removed. Account usage returned to 15,578,161 KiB. Guest network counters recorded under 36 MB combined transfer. |

Use [Hetzner's published fingerprints](https://docs.hetzner.com/storage/storage-box/general/)
for each port. The test observed different host keys on ports 22 and 23.
Follow [Borg's transaction rollback procedure](https://borgbackup.readthedocs.io/en/1.4.5/usage/notes.html#rolling-back-a-transaction)
on a separate copy before any unrestricted compaction. The test kept the
last good commit at transaction 9 and discarded newer segments and generated
indexes only on the copy. Always determine that boundary from the affected
repository's own history. A successful compact exit status alone proves nothing.

This result applies to the two tested keys and paths. It does not protect
against compromise of the maintenance key, account password or provider control
plane. No attempt was made to rewrite the live authorization file using a
restricted key. The file access checks used only disposable canaries.

## Workstation feasibility and enrollment concurrency

The Linux package check runs the [workstation drill](backup-admin.md) with
a local Borg server, a disposable OpenSSH agent and a synthetic vault CLI.
It checks explicit identity selection, refusal of a missing agent key,
duplicate writer detection including RFC4716, item creation through stdin,
readback by ID, archival and fresh-state recovery from an exported key.

In a disposable Linux test guest on 2026-12-21, the dedicated Hetzner test
account accepted a fresh restricted writer. The workstation CLI checked the
downloaded authorization file. A separate test harness initialized a fresh
encrypted repository, observed a transaction log advance after a 16 KiB
write and verified the archive ID and payload from a clean Borg client.
The original authorization file and mode were restored, the writer was
denied, and the test repository, temporary authorization file and new empty
parent directory were removed. The pre-existing test administrator key
remained authorized. The account was not compacted during this run.

A separate disposable guest used a synthetic Incus API, real loopback SSH
and Borg. A paused enrollment allowed a second lock holder, status and
morning dispatch while rejecting a duplicate enrollment. The other service
was not due in that window. An injected lifecycle marker prevented activation
and survived the failed attempt. Resolving that synthetic operation allowed
resume with the same key and repository. These checks do not replace the
full nested container and VirtioFS VM lifecycle suite.

### Signed enrollment pilot

The disposable Hetzner test account accepted a fresh restricted writer.
The drill checked authorization readback, port 22 denial, forced-command
restrictions, Borg transactions, encrypted handoff, simulated vault readback,
key re-import and receipt acceptance. The original authorization bytes and
mode were restored, the new writer was denied, and the synthetic repository
and temporary files were removed. Existing test admin access was preserved.
This run used a test key file before the client switched to agent-only access.

A separate disposable Incus guest exercised the agent-backed local and
workstation clients with real loopback SSH and Borg, a synthetic Incus API,
a stand-in for the 1Password CLI and a loopback SSH substitute for Tailscale.
It covered a wrong forced command, interrupted enrollment and retry, refusal
of manual completion, receipt tampering and termination of the waiting helper.
Live Tailscale, 1Password, existing repository adoption and full container
and VirtioFS VM recovery remain unverified by these drills.

### Deployment and replacement writer drill

Run [hostlab-bootstrap.py](../tests/hostlab-bootstrap.py) on a **fresh**
disposable nested NixOS backup lab only. Never run it on a service host.
It creates synthetic users, a loopback SSH server, test agents, a stand-in
vault and an unprivileged relay. It replaces the service unit command for the
current boot. The paired Debian images use fixture-only initialization and
health checks. These tests do not exercise a production guest release.

Use the bootstrap procedure above with the test-only outer project. Import the
two Debian images with aliases `hostlab-container` and `hostlab-vm`. Skip the
shared-repository setup. Put the matching packaged versions of `backup-guests`,
`deploy-guest` and `backup-admin` first on PATH. Install the matching
`backup-enroll-relay` on the lab host through its NixOS configuration.

```sh
set -e
python3 tests/hostlab-bootstrap.py setup
for type in container virtual-machine; do
  python3 tests/hostlab-bootstrap.py "$type"
  python3 tests/hostlab-bootstrap.py rotate "$type"
  python3 tests/hostlab-bootstrap.py retire "$type"
done
python3 tests/hostlab-bootstrap.py loss
python3 tests/hostlab-bootstrap.py restore container
backup-guests with-lock -- incus stop hostlab-restore-container --project prod --timeout 100
python3 tests/hostlab-bootstrap.py restore virtual-machine
python3 tests/hostlab-bootstrap.py offline
# After the restarted VM is ready, exercise retirement and name reuse.
backup-guests with-lock -- incus stop hostlab-restore-virtual-machine --project prod --timeout 120
python3 tests/hostlab-bootstrap.py recreate container
python3 tests/hostlab-bootstrap.py retire container
python3 tests/hostlab-bootstrap.py recreate virtual-machine
```

The inner project is entirely synthetic. The loss step requires all fixture
writers revoked and every guest removed. It quarantines test state and removes
fixture images. Restore must discover the point through the vault, authorize
a new writer, import the retained exact image, validate both markers and
complete a new capture. The offline step dispatches a newly due window and
reads a changed sentinel from each new archive. Destroy the outer test VM
after inspection. Do not reuse its credentials.

This is a state-loss simulation on one disposable host. The separate
[release gate](backup-admin-plan.md#complete-host-loss-acceptance-test)
also requires independent clean-machine bootstrap, live test integrations
and fault cases. Record each separately.

### Lifecycle pilot results, 2026-12-21

The disposable nested lab ran Incus 7.7, ZFS and Borg 1.4.5. Both Debian
fixtures passed signed reservation, resumed provisioning, first verified
backup, rotation to a different image, retirement and writer denial.
Rotation ran separately from the recovery drill. The first restore attempt
correctly rejected missing service volume markers. The corrected fixtures
included both markers and the VM used VirtioFS for both volumes.

After quarantining local state and removing fixture images, the operator
catalog found both services with their original writers revoked. Each
recovery used a fresh restricted writer, imported the exact retained image,
restored both volumes and completed a new backup. With admin clients offline,
we extracted newly changed sentinel data from both scheduled archives.
Recreating each name yielded two distinct service IDs and repositories per
name and preserved the retired records.

The provider used loopback OpenSSH with forced commands. Vault and Tailscale
interactions used stand-ins. Guest setup remained pending on the Debian
fixtures. A second clean machine, live test integrations, production guest
setup and the remaining fault cases still need independent evidence.

### Independent maintenance and verification experiments, 2026-12-21

The [maintenance pilot](backup-maintenance.md) uses a signed inventory on
the workstation. The package tests exercise chain tampering, authorization
formats, inventory changes during approval, missing or held points, replayed
release, an isolated segment rollback and a real encrypted local Borg compact
with full checks and extraction of both survivors. Grace expiry uses a
simulated clock. These fixtures never contact hosted storage.

[Host exclusion drill](../tests/hostlab-maintenance.py) runs only in a fresh
disposable NixOS test container named `maintenance-p78`. Supply packaged
`backup-guests`, OpenSSH and Python on PATH. Keep `hostlab-signing.py` beside the script.
The only argument selects a stage.

1. `setup` creates synthetic identities and an admin relay, acquires the real
   host lifecycle lock, then interrupts the session. Check that a competing
   command and a wrong resolution ID fail.
2. Inspect the exact marker, journals, relay socket and running processes.
   Resolve only the test operation ID after confirming termination.
3. `finish` checks signed release, persisted evidence and a subsequent command.
   `interrupt` can repeat the loss test before retirement.
4. `retire` changes the synthetic identity to retired and starts two
   loopback-only SSH servers with no authorized keys for the test account.
   Confirm explicit denial on both ports and a signed release. Remove
   the disposable outer container after inspection.

The ephemeral Incus test container passed interruption, exclusion across
process exit, wrong-ID refusal, matching-ID resolution, successful signed
release and retired-writer authentication denial on both loopback ports.
The relay used a test signer on the same disposable machine. The last signed
release predated the next interruption and could not clear its exclusion.
The container was removed. Real operations require independent custody on
the workstation. The workstation CLI rehearsal separately reclaimed
1,052,421 segment bytes from a local fixture with 1 MiB of obsolete data.
Hosted denial, provider-specific rollback and maintenance over live Tailscale
remain separate acceptance steps.

#### Verification traffic

Run [backup-performance.py](../tests/backup-performance.py) with Python 3,
Borg 1.4.5 on PATH and the packaged read adapter as its first argument.
Find the adapter in the package closure.

```sh
package=$(nix build --no-link --print-out-paths --max-jobs 1 --cores 1 path:.#backup-guests)
reader=$(nix-store -qR "$package" | grep -- '-backup-guests-borg-read$')
python3 -ISB tests/backup-performance.py "$reader"
```

We measured three reads per mode in alternating order against a local
`borg serve` over metered pipes. Each read opens a fresh client session.
The baseline consists of 32 incompressible 8 MiB files. One new capture
reuses every file, another replaces one file. The manifest and layout are
always read. Counts include Borg protocol traffic and exclude SSH framing.

| Capture | Reader | Volume bytes reused | Download bytes | Wall seconds | CPU seconds |
| --- | --- | ---: | ---: | ---: | ---: |
| Unchanged | Full | 0 | 268,450,656 | 2.128 | 2.249 |
| Unchanged | Incremental | 268,435,456 | 19,976 | 0.796 | 0.791 |
| 8 MiB replaced | Full | 0 | 268,450,806 | 2.117 | 2.237 |
| 8 MiB replaced | Incremental | 260,046,848 | 8,409,195 | 0.849 | 0.847 |

The baseline create sent 268,455,444 bytes in 2.561 seconds. Unchanged
create sent 1,861 bytes in 0.847 seconds. Changed create sent 8,397,310
bytes in 0.919 seconds. Peak child RSS across the verification experiment
was 322,556 KiB. CPU includes the local server and metering. These results
isolate the reader. They do not measure provider throughput, ZFS usage,
service downtime, lifecycle lock time or multi-terabyte index costs.

The reader rejected a missing baseline. The host checks repository, archive
ID and age before selecting a baseline and falls back to full on mismatch.
We flipped one byte in a new data segment and both reads failed. Flipping a
byte in a reused segment failed full verification but passed incremental
verification. We restored the bytes and repeated the full read successfully.
Keep fresh captures and full lifecycle checks. Scheduled incremental
verification retains its existing opt-in and 40-day bound.

#### Logical retention

With 28 synthetic daily captures, independent local repositories and
`--keep-daily=7`, all three runs ended with the last seven dates. Each prune
checked surviving names. Peak counts include the point just created before
prune. The 28-day interval is a four-week proxy for monthly maintenance.

| Prune interval | Peak visible points | Prune runs | Total prune seconds |
| --- | ---: | ---: | ---: |
| Daily | 8 | 28 | 11.602 |
| Weekly | 14 | 4 | 1.754 |
| Four weeks | 28 | 1 | 0.427 |

Weekly pruning merits a larger trial for short histories. Earlier logical
deletion shortens the visible recovery window and does not reclaim storage.
Keep monthly full verification and logical pruning together until the host
can enforce independent holds and protect verification and rollback pairs.

## Coverage, onboarding and monitoring

Use a fresh disposable lab with the loopback provider, Debian fixture images
and packaged commands from the signed enrollment drill. Copy the tests together, including
`hostlab-signing.py`, and install the packaged relay. Run from the tests
directory as root. Keep this run separate from the host loss drill.

```sh
set -e
python3 hostlab-bootstrap.py setup
python3 hostlab-bootstrap.py container
python3 hostlab-bootstrap.py virtual-machine
python3 hostlab-health.py check
python3 hostlab-health.py onboard
backup-guests migration status
backup-guests history --latest
deploy-guest status prod --details
# Allow all three captures to age past the synthetic missed window.
sleep 125
bash hostlab-monitor.sh
python3 hostlab-health.py retire
```

The checks exercise cancellation before writer creation, stale verification,
a mismatched archive ID and a temporarily inaccessible repository. Onboarding
uses the default workstation profile and session menu. It preserves a third
guest's UUID and markers on both volumes. The monitoring test runs under
systemd with an isolated schedule and local success and failure units. It
requires Zürich timezone data in the package even in a clean environment.
Retirement removes the synthetic container, revokes its loopback writer and
checks that fleet verification continues for live services. These checks use
simulated 1Password and Tailscale and do not deliver external alerts.

On 2026-12-22 the x86_64 Linux lab passed these checks with two containers
and a VirtioFS VM. The lab used a prebuilt NixOS base with updated packages,
relay group, default profile and systemd command overrides. A supplemental
systemd run bound a temporary schedule over the settings file for dispatch
only. With the night window set one minute in the past, all three capture
timestamps advanced. Repeating dispatch with the same window left all three
unchanged. The initial overdue test exposed a missing timezone database in
the systemd environment. After packaging tzdata, both CLIs agreed on the
next window and the overdue hook fired. The new workstation wizard still
needs a native macOS run.

## Rotation verification and lock duration

Use a fresh signed loopback fixture with the same Debian aliases as the
onboarding drill. Run from the tests directory inside the disposable VM.
Use the larger volume declaration only for this drill. Both synthetic
guests need room for 1 GiB of random bytes plus an 8 MiB change each.

```sh
set -e
HOSTLAB_LARGE=1 python3 hostlab-bootstrap.py setup
for kind in container virtual-machine; do
  python3 hostlab-bootstrap.py "$kind"
  python3 hostlab-rotation.py "$kind"
done
backup-guests verify --wait
backup-guests prune --plan
```

The test compares fresh safety captures on the same encrypted repository,
checks the reported read and reuse counts and expires a synthetic receipt.
The following rotation must create a recovery point under the new image,
preserve the full-read timestamp from the forced fallback, and preserve the
1 GiB digest. A separate scoped scrub then verifies all retained payloads.
Lock duration includes quiescing, snapshots, resume, upload, verification
and cleanup. It excludes waiting for the lock and the later rebuild itself.

### Rotation measurements on 2026-12-22

The disposable 4 GiB, three-vCPU x86_64 NixOS VM ran Borg 1.4.5 through
loopback SSH with signed test enrollment and simulated Tailscale and
1Password. The two nested guests each held 1 GiB of random data on ZFS.
These are individual successful captures in seconds under the journal lock.
They do not predict WAN transfer rates or multi-terabyte elapsed time.

| Guest | Seed | Unchanged full | Unchanged incremental | Added 8 MiB | Expired baseline |
| --- | ---: | ---: | ---: | ---: | ---: |
| Container | 12.565 | 6.858 | 3.174 | 3.312 | 7.023 |
| VirtioFS VM | 14.559 | 8.436 | 3.853 | 4.095 | 8.298 |

Both unchanged incremental captures read zero volume bytes and both changed
captures read 8,388,608 volume bytes. Root image and metadata checks still
ran. The expired receipt forced a full read. A separate 256 MiB run of
`backup-performance.py READER --verification-only` detected new damage
immediately and detected reused damage on full readback.

On the first VM attempt a second stop during boot timed out after 120 s,
leaving a quiescing journal and the guest running. After confirming the
operation had ended and the service was running, the test abandoned that
incomplete point and repeated the comparison with `HOSTLAB_REUSE_SEED=1`.
The test now waits for the guest agent and systemd-logind between runs.
This readiness wait is outside the measured lock. No forced shutdown was used.

Both rotations preserved the volume digest and full-read timestamp and
passed scoped full verification. Fleet verification then recorded separate
lock holds of 6.829 s and 8.045 s. The retention preview succeeded and both
signed catalogs matched. The run used a NixOS lab base with the three
updated Nix packages and the fixture's systemd overrides. The Nix module
was checked separately through the backup timer check. This run did not
apply pruning or repeat disaster recovery.

## Fresh-disk host loss drill

**2026-12-21 · Local and Hetzner recovery passed with a mock vault.** The
[release gate](backup-admin-plan.md#complete-host-loss-acceptance-test)
still requires a hosted rehearsal with a real disposable 1Password vault.
Keep production cutover and hosted compaction disabled.

### Evidence

Three distinct VMs ran in the restricted Incus test project. The source
and replacement booted the same NixOS lab closure with identical logical
host name. Their machine IDs, SSH host keys and pool GUIDs differed. The
source fast pool GUID was `11837610921024984492`, the replacement's was
`1550780810386528414`. The replacement started with no nested guests,
images, registry, backup credentials, client state or access to source
disks. The source was stopped and detached before import, then deleted.

Only the synthetic provider contents and SSH server key for port 23,
stand-in vault with recovery items and administrator identities, and Git
bundle crossed the boundary on a dedicated 10 GiB test volume. All three
input SHA-256 hashes matched after transfer. The restored checkout was
`c54086abc67da2a98af9e353af7defd4f0f7fe0a`. The port 23 pin matched.
Port 22 used each lab VM's own SSH host key and was pinned afresh through
the console. No old host key, profile, host journal, enrollment receipt,
writer credential, Borg cache or guest root was imported.

The table identifies the selected persistence archives by the suffix after
`backup-guests-lab--prod--hostlab-restore-<role>--backup-guests-`.
Elapsed time runs from inspecting the pair through successful post-restore
capture and guest checks. The first row includes an interrupted import
and retry while the sibling repository was unavailable.

| Role | Full service ID | Point suffix | Seconds |
| --- | --- | --- | ---: |
| container | `549517075c65409a93a5d1d07df8ba41` | `1797868105509283874-10292` | 40.5 |
| sibling | `6788e651a6944b52b0e1196edbabb872` | `1797868116058747971-11761` | 25.8 |
| virtual-machine | `00c0421e95b9476f93dfef112fbcc386` | `1797868181434639422-14550` | 56.0 |

- The two containers shared one pinned contract and image fingerprint
  `cfee21e2deceb7de5136a5a34c5140ed82a6a7c2a00b1447414a754e16cb8c7f`.
  The VM used `e7ce8804c20b796cbd14b235992d82a41f908b7118c707ca027fd8399b41fade`.
  Both VM mounts reported VirtioFS. Each live service received a fresh
  restricted writer. All four previous keys failed authentication explicitly
  on ports 22 and 23. The retired container with ID
  `dffaa61b6d4c46a29c364373d5bf7dda` kept its own two readable points.
- A name-only selection, wrong passphrase, mismatched escrow repository ID
  and deleted image on an isolated repository copy failed before import.
  The partial catalog failed as expected. Selection by full ID still worked.
  Cancelling at the confirmation code left a pending generation. Retry
  reused that generation and produced one writer rule and one binding.
- For six restored volumes, the content was the SHA-256 hex digest of the
  full guest name, slash and mount role, followed by a newline. Each file
  retained UID and GID 1234, mode 0640, read access for UID 1235 and denial
  for UID 1236. Both fixture health markers passed. Disposable root bytes
  were absent. The sibling capture with an external disk recorded the
  dependency and omitted the external sentinel. Restore used a subsequent
  point after detaching that disk. Automated restore of a layout containing
  an external device remains unsupported.
- With the fixture admin home and vault disconnected, the dispatcher ran
  a newly due night window. Each service produced a new recovery point.
  The third VM mounted the test volume read-only, extracted private scratch
  copies and ran Borg 1.4.5 `check --verify-data` for all four repositories.
  It compared escrowed keys, repository IDs, every prior archive ID and
  image references. All 10 original points survived. Each active repository
  gained the mandatory post-restore point and one scheduled point. The
  independent reader recovered all three changed sentinels and both
  identity files per service. The retired repository was unchanged.
- Removed all three drill VMs and the custom volume. No hosted storage or
  production data was accessed. The older benchmark containers remained
  stopped with the operator-approved 256 MiB and one CPU each.

This used real nested Incus, ZFS, OpenSSH and encrypted Borg repositories.
Each lab used a fresh local administrator account and an unprivileged
relay in place of Tailscale SSH. The vault and provider were test fixtures.
Health checks used Debian fixture markers. These timings exclude machine
bootstrap and WAN transfer. No live application or tailnet identity was
restored.

### Hetzner host loss rehearsal

On 2026-12-21 we repeated the drill against the dedicated test Storage Box
with Borg 1.4.5, real SSH and a separate restricted writer per repository.
An isolated administrator account and relay stood in for the workstation
and Tailscale SSH. A file-backed vault stood in for 1Password. The original
test administrator key stayed in its benchmark guest. A temporary test
administrator managed only the drill's four repositories and writer rules.

The source writers were revoked and denied on both ports before deleting
the source VM. The replacement received the mock vault, test administrator
material and a Git bundle at `add7c199b1d2fcfd7e1c9293a24622e100d87a9c`.
All Borg data remained on Hetzner. The replacement rejected an ambiguous
reused name and a mismatched repository ID. A wrong sibling passphrase
failed the catalog but allowed targeted container recovery. Cancelling
import and retrying reused the pending writer generation.

The first restore plan passed, but the supervised worker dropped
`INCUS_BACKUP_BBR_HOST` and the SSH helper refused the connection. After
confirming no guest, volume or image was created, we resolved the failed
operation and installed a patched host binary. The retry kept the enrolled
host check and BBR enabled. Container timing starts at the second plan,
after import. Sibling and VM times include import. All include the mandatory
post-restore backup and volume checks. These are small synthetic fixtures.

| Role | Service ID | Selected point suffix | Seconds |
| --- | --- | --- | ---: |
| container | `f681e7138ac341ed8e3228dd9d38f1cd` | `1797877005951419288-6587` | 28.4 |
| sibling | `f7454a833e9e40d195cab2b016b2e479` | `1797877092624832090-9903` | 58.8 |
| virtual-machine | `3e9d6b46188248b0ba02ded30c02e5c9` | `1797877205102932765-12194` | 101.7 |

Both containers recovered image
`fe32a902ef829d40928fdbabb648897aad3a7437543b4b7a096246fc22173c02`.
The VM recovered `a1b27cc4706b8775f24ceefb03a988dc57d1849acc30b9cc4ea8751659b459f9`
with both mounts on VirtioFS. All six volumes passed the same identity,
ownership and ACL checks as the local drill. Mutable root markers were
absent. With the fixture administrator home hidden, a newly due night
dispatch produced three more recovery points.

After all three replacement writers were denied on ports 22 and 23 and
the replacement VM was stopped, a third VM mounted the mock vault read-only.
Using fresh caches, it ran `borg check --verify-data` on all four remote
repositories, matched exported keys and repository IDs against escrow,
and compared every original archive ID against the pre-loss inventory.
All nine original persistence points and four image archives survived.
Each active repository gained exactly two points. The reader extracted
the changed sentinel and both identity files from each scheduled point
and checked its image reference. The retired container repository
`3550eec309454e97a0c8ab1a34ca7a2f` was unchanged and readable.

Cleanup rechecked repository and archive IDs before removing the four
fixtures and their empty parent. The original administrator restored and
verified the exact pre-test SSH authorization bytes and mode. Both ports
rejected the temporary administrator key. All three drill VMs and the
mock vault volume were deleted. Both benchmark guests were left stopped.

### Live workstation rehearsal

On 2026-12-21 the Apple Silicon workstation proved possession of both
1Password SSH agent keys. A Tailscale SSH check allowed the admin relay
on a disposable host tagged only `tag:backup-test`. The workstation verified
the container writer rule and transaction advance on the dedicated Hetzner
box, read back the live test vault item and verified recovery of the probe.
The host confirmed a signed binding and reported the container as protected.
After seeding ownership and ACL fixtures on both volumes, the second upload
took 0.9 seconds and incremental verification took 0.7 seconds. A separate
`backup-guests history hostlab-restore-container --verify` passed for both
points and the paired image. These are small fixture timings.

After source removal and writer revocation, the same workstation selected
both latest points from the live vault and Hetzner inventory. It used its
prior signed receipts to check old writer removal. Both sessions completed
over Tailscale SSH. The replacement had no existing guests. Times below
cover the supervised restore command including the post-restore backup,
excluding enrollment, planning and subsequent fixture checks.

| Guest | Selected point suffix | Restore seconds | Night dispatch suffix |
| --- | --- | ---: | --- |
| Container | `1797894458216514017-4300` | 25.0 | `1797897002955400925-5410` |
| VirtioFS VM | `1797895103425265969-6495` | 55.3 | `1797897008265867794-5410` |

Both base image fingerprints matched the pre-loss records. All four
volumes passed the deterministic identity, ownership, mode and ACL checks.
Both VM mounts used VirtioFS. Mutable root markers were absent. Both
services reached protected status and their registry UUIDs matched Incus.

After changing both sentinels, a private mount namespace temporarily set
the night window to the next minute. The normal dispatcher ran once without
the workstation or vault. This tested dispatch independently of timer firing.
It verified 35 new bytes for the container and 41 for the VM, reusing prior
verification for 304 and 328 bytes respectively. Each repository gained two
persistence points. Fresh Borg clients on the replacement checked all six
original archive IDs, extracted both scheduled sentinels and all four
identity files, checked service bindings and passed `borg check --verify-data`.

The replacement was stopped and its two writer rules removed. The provider
authorization file matched the saved pre-replacement state. With the host
offline, the operator ran the independent reader on the Mac. Both repositories
passed direct checks against 1Password and Hetzner. The reader verified all
six original archive IDs, compared each exported repository key with escrow,
checked the scheduled manifests and paired images and extracted both changed
sentinels and all four volume identity files into memory.

The first reader used empty Borg state and an existing public profile.
The operator then ran a second reader on the same Mac in an empty temporary
home. It rebuilt the profile using independent public pins, the live test
vault and the desktop SSH agent. It discovered both repositories from escrow
without the previous profile, receipts or Borg cache. It selected the newest
point in each repository, checked the escrow key, manifest and image pairing,
and recovered the changed sentinel and both volume identities for each guest.

| Service | Scheduled point (UTC) | Image fingerprint prefix |
| --- | --- | --- |
| Container | 2026-12-21 23:50:02 | `24e7aefd1233` |
| VirtioFS VM | 2026-12-21 23:50:08 | `e51ecf8981af` |

The reader removed its temporary state. The full host import earlier in the
drill used the workstation's existing receipts. A complete import and restore
initiated from a fresh workstation remains untested with the live vault.

Cleanup on 2026-12-22 restored and rechecked the original Storage Box SSH
authorization contents and mode. After matching both repository IDs against
the pre-loss inventory, the administrator removed the two synthetic repositories
and verified their empty parent was gone. The disposable replacement VM was
deleted. Both earlier benchmark guests remain stopped. This cleanup did not
modify 1Password items or Tailscale device registrations.

### Fresh-disk recovery drill

A fresh-disk run on 2026-12-23 used three sequential outer VMs. The source
was deleted after revoking the four synthetic writers and confirming denial
on both SSH ports. A separate filesystem volume carried only the synthetic
provider, vault and Git bundle. The replacement had a new machine ID and
different pool GUIDs. DHCP reused the source address. This does not establish
address-change behavior or test actual Tailscale re-enrollment.

The replacement rejected an ambiguous service name, wrong repository,
incorrect passphrase and missing image. An interrupted credential import
resumed with the reserved writer. Recovery including the post-restore
point took 41.5 seconds for the first container (including the interruption),
28.1 seconds for the second and 58.5 seconds for the VirtioFS VM. These
are fixture timings, excluding host installation. All six volume identities,
owners and ACLs matched. No seeded data was lost relative to the selected
points. Changes after those points and external data were outside the test.

An independent third VM with
the off-site volume mounted read-only verified all four histories, full
Borg integrity and the three scheduled sentinels. No hosted account,
real vault or tailnet was involved.

### Repeat on disposable infrastructure only

Use the [bootstrap procedure](#bootstrap) with two separate VM root disks,
the same pinned lab system and the packaged host, deployment and workstation
tools first on PATH. The outer source VM used 2 GiB RAM, the replacement
3 GiB and both used three CPUs and 52 GiB root disks. Use an independent
test-only filesystem volume attached as `offsite` at `/offsite` on just one
stopped VM at a time. Never snapshot or clone the source for replacement.
The portable volume contains synthetic secrets. Never export it to Git,
a shared log or an operator vault.

Copy [hostlab-bootstrap.py](../tests/hostlab-bootstrap.py),
[hostlab-loss.py](../tests/hostlab-loss.py) and
[hostlab-signing.py](../tests/hostlab-signing.py) together. Install the matching
`backup-enroll-relay` on both hosts.
Use x86_64 Debian 13 images with the aliases specified above on the source
only. The ACL probe uses the x86_64 Linux syscall number. In the source
lab, from the tests directory, run the following stages in order.

```sh
set -e
python3 hostlab-bootstrap.py setup
python3 hostlab-bootstrap.py container
python3 hostlab-bootstrap.py retire container
python3 hostlab-bootstrap.py container
python3 hostlab-loss.py create-sibling
python3 hostlab-loss.py seed container
python3 hostlab-loss.py seed sibling
python3 hostlab-bootstrap.py virtual-machine
python3 hostlab-loss.py seed virtual-machine
python3 hostlab-loss.py export
sha256sum /offsite/*
```

Record public IDs, expected fingerprints and checksums independently.
Stop the source, detach the volume, verify fresh machine and pool identities
and attach the volume to the replacement. Check hashes before consuming
any input. Do not run the ordinary setup or import Debian images there.
Run `python3 hostlab-loss.py rebuild` once. Verify the provider pin and Git
revision. Select the new container, sibling and VM service IDs from the
inventory using independent evidence to resolve the reused name.

```sh
set -e
python3 hostlab-loss.py faults "$container_id"
python3 hostlab-loss.py restore "$container_id" --isolate
python3 hostlab-loss.py restore "$sibling_id"
python3 hostlab-loss.py restore "$vm_id"
python3 hostlab-loss.py schedule
sha256sum /offsite/after.tar
```

Stop the nested fixtures under `backup-guests with-lock`. Stop the
replacement and detach the volume. Attach it read-only to a third blank
test VM named `loss-reader`. Set that VM's transient hostname to
`loss-reader` if needed. Supply Borg 1.4.5, Python, tar and findmnt.
Compare the final transfer hash and run
[hostlab-loss-reader.py](../tests/hostlab-loss-reader.py) as root with
assertions enabled. Inspect failures before cleanup. Detach the volume
and remove only this drill's resources. Verify the volume and guests are gone.

## Signed retention and cutover rehearsal, 2026-12-22

In a disposable 3-vCPU, 4 GiB, 52 GiB Incus test VM, run
`tests/hostlab-bootstrap.py setup` and then `tests/hostlab-cutover.py` once
per stage, in order. The script requires the synthetic host marker, lab
hostname and loopback Storage Box identity. It uses real nested Incus, ZFS,
Borg 1.4.5, SSH and an agent with synthetic 1Password and Tailscale adapters.

- `prepare`, `shared`, `hostlab-restore-container`,
  `hostlab-restore-virtual-machine` and `dispatch` exercised a shared encrypted
  append-only local repository and separate encrypted repositories over
  loopback SSH. Both existing guests kept their UUIDs and both volume markers.
  The gap between last shared and first signed capture was 42 seconds for
  the container and 65 seconds for the VirtioFS VM. A later scheduled point
  passed the 1,800-second test limit. A zero-second limit failed.
- `retention` blocked a held logical deletion, allowed it after signed release
  and restored the exported audit chain to empty client state. `rotate` and
  `audit` replaced the container writer, verified explicit denial of its
  predecessor and continued the independent inventory.
- `rollback` captured both guests with the shared writer again, checked
  previously retained archive IDs and extracted the data markers. After
  restoring the per-instance configuration, doctor and `verify --wait`
  passed for both repositories.
- `compact` refused early reclaim, then simulated 30 days only in the
  eligibility calculation. It exercised both full reads, the pinned compact
  command, survivor checks and signed host release on the container repository.

These small fixtures measure procedure timing. They do not predict multi-TB
transfer rates. This run did not exercise external alert delivery, a real
provider compact, a real month of aging or another complete blank-host restore.
See the [operator rollout gates](backup-rollout.md).

## Rolling recovery rehearsal

Use a fresh disposable host lab with the loopback SSH fixture from the
cutover rehearsal. Run setup, prepare and the two signed enrollments. Keep
the packaged tools on PATH in both the shell and the systemd backup units.
Copy [hostlab-rolling.py](../tests/hostlab-rolling.py) alongside the cutover
and bootstrap scripts. Run the stages in order with Python assertions enabled.

```sh
for stage in hold publication retry restore remote incremental
do
  python3 tests/hostlab-rolling.py "$stage" || exit 1
done
```

- `hold` protects one member and checks that both members survive, then
  releases the hold and checks that the next success removes the older sets.
- `publication` temporarily makes the local record directory read-only.
  Replay must verify the committed archive without uploading it again.
- `retry` interrupts loopback storage after capture, writes newer data in
  the live guest and checks that replay preserves B and removes A.
- `restore` tests local selection, hides the record to exercise the matching
  Borg fallback plan, then restores the original point with native ZFS clones.
- `remote` explicitly selects the same encrypted archive. Check both volumes,
  a 48 MiB random file digest, hard links, a symlink and mount cleanup.
- `incremental` changes one file, schedules the next window and checks both
  local hashing and remote chunk reuse. It finishes with a full local
  comparison, full repository verification and a pruning preview.

These fixtures exercise correctness on a container and a VirtioFS VM.
Loopback timing does not predict provider throughput. Dispose of the whole
test VM after inspecting results, including retained roots and clone sources.

## Borg subprocess supervision

Use a fresh disposable NixOS test VM with an empty host journal, packaged
`backup-guests`, Borg 1.4.5, Python 3.14, OpenSSH and coreutils on PATH.
Run the [supervision test](../tests/hostlab-supervision.py) as root after
creating the empty marker `/run/synthetic-supervision-lab` in that VM only.
The script starts an isolated SSH server on loopback port 2222 with a fresh
key and a forced Borg command restricted to a temporary directory. It creates
a 256 MiB random fixture in an encrypted synthetic repository.

The test interrupts live verification with Ctrl+C, TERM, HUP and abrupt
runner death. The last case stops the reader first to force cleanup escalation.
Check that the host lock survives the runner, descendants exit and the
repository reopens. The test also interrupts the persistent worker during
its pre-compaction check, holds a repository lock to exercise diagnostics,
pauses SSH for a terminal progress update and runs a final full verification.
Remove the test VM after checking for remaining processes. This exercise
does not require production access or a hosted repository.

## Concurrent repository checks

In the same disposable VM, after the supervision test and before disposal,
put Git and runuser on PATH. Copy [the synthetic deployment](../tests/deploy-guest-definition.nix)
to `/root/deployment.nix` and run [the fleet test](../tests/hostlab-fleet.py)
as root. It requires the marker above, no Incus daemon and no existing
deployment or backup configuration. It installs a synthetic read-only Incus
API fixture and three encrypted Borg repositories served on loopback port
23. The test intentionally leaves its fixture in the disposable VM.

Pause two full checks with a limit of two, exercise a conflicting check and
an unrelated service, then verify ordered history, failure isolation,
single-worker queueing and unattended prune with no eligible removals.
The Rust Borg integration tests separately exercise actual deletion and
refusal after catalog drift. These checks do not exercise a guest shutdown,
a live ZFS restore, hosted storage or a real password vault.

## Single-terminal production lifecycle rehearsal

On a fresh nested backup lab, import the two Debian fixtures described above.
Use the new lab system's host commands. Append the absolute Nix store
`bin` directory of the matching workstation package to PATH so that
`backup-admin` resolves there and `backup` still selects the host gateway.
Keep the checkout and tests in their normal relative locations. The fixture
configures temporary users, a loopback SSH server and synthetic credentials.
Destroy the disposable outer VM at the end. Never run this on a service host.

```sh
set -eu
python3 tests/hostlab-bootstrap.py setup
python3 tests/hostlab-console.py setup
python3 tests/hostlab-console.py bbr
python3 tests/hostlab-cutover.py prepare
for kind in container virtual-machine; do
  python3 tests/hostlab-console.py enroll "$kind"
  python3 tests/hostlab-console.py jobs "$kind"
done
python3 tests/hostlab-console.py evidence container
python3 tests/hostlab-console.py rotate container
python3 tests/hostlab-console.py audit container
python3 tests/hostlab-cutover.py retention
python3 tests/hostlab-console.py compact
python3 tests/hostlab-console.py deploy
python3 tests/hostlab-console.py cancel
python3 tests/hostlab-console.py drift
for kind in sibling container virtual-machine; do
  deploy-guest remove prod "hostlab-restore-$kind" --yes-data-loss
  python3 tests/hostlab-console.py revoked "$kind"
done
python3 tests/hostlab-bootstrap.py loss
for kind in container virtual-machine; do
  python3 tests/hostlab-console.py restore "$kind"
done
```

The evidence step checks the audit lock boundary, the catalog-bound full
check hint, a lost Document creation response, idempotent upload and restoring
a clean local chain using an independently held digest. Before configuring
the synthetic host, run `python3 tests/deploy-guest-live.py --catalog-only
PACKAGE guests/t3code/deployment.nix` with the deploy-guest store path in a
fresh nested lab for the separate alias publication and retry test.
The fixture also stages four distinct synthetic releases from one commit.
It checks peak download and attestation concurrency, cancellation during
stalled transfers, access to the lifecycle lock, cache exclusion, plain
journal output, terminal redraws and idempotent publication. The GitHub
responses are synthetic. Incus imports and alias updates use the nested
daemon and real ZFS pools.

The test substitutes loopback OpenSSH for Tailscale and a temporary vault for
1Password. It exercises sudo, the unprivileged relay, a real SSH agent, SFTP
replacement, restricted Borg writers, Incus and ZFS. The compaction fixture
rejects a premature reclaim, then signs dated synthetic evidence in the lab. The
drift fixture adds a snapshot after the removal preview and requires refusal.
The loss fixture quarantines old client and host state on the same VM.
Live provider behavior, real tailnet approval, workstation desktop integration
and recovery on separate physical hardware require independent validation.

### Progress and worker comparison

The jobs stage above checks short job IDs, JSON snapshots, a terminal
reconnect, plain logs, the saved summary, recovery history and the actual
download difference between a warm capture and a forced full read. To
exercise the scheduled dashboard and migration check after compact, use
the following sequence before deploying a sibling. The migration check
requires both a shared capture and a later signed capture before dispatch.

```sh
python3 tests/hostlab-cutover.py shared
backup-guests run --yes
python3 tests/hostlab-cutover.py dispatch
```

Dispatch waits for a synthetic window and checks the published archives
in the completed job. Run these commands only in the isolated lab.

For a separate performance run, stop the single-terminal procedure after
the sibling deployment. Run `python3 tests/hostlab-console.py benchmark`
in that disposable VM. It creates a fourth independent instance, writes
16 MiB of fresh random data per guest for each upload round, then runs
two full checks of the same repositories. It disconnects an attached
terminal during each job and follows from a new process. The test restores
the original worker configuration even on failure. Use a fresh lab for
the deployment console procedure. Loopback timings include CPU, ZFS and
guest restarts and cannot predict hosted network performance.

#### Loopback observations

In the December 2026 rehearsal, the outer VM had three vCPUs and 5 GiB
of RAM. A warm capture and an explicit full capture of the same guest
produced the following measured Borg traffic. The tiny persistent files
make the cost of checking an unchanged image particularly visible.

| Guest | Incremental received | Forced full received |
| --- | ---: | ---: |
| Container | 14,316 B | 105,635,111 B |
| VirtioFS VM | 20,587 B | 356,460,218 B |

The four-service test used three containers and one VM. Upload rounds
changed 64 MiB in total each time. Both verification runs checked the
same history, receiving about 976 MB. Times include startup and all
service checks. Each cell represents one run.

| Operation | Two workers | Four workers |
| --- | ---: | ---: |
| Capture, upload and verify | 10.77 s | 9.08 s |
| Full verification | 8.09 s | 6.01 s |

One-second samples observed two and four simultaneous checks. Many
uploads finished between samples. Warm caches and fixed run order can
influence times. Keep per-provider tuning separate from this rehearsal.

## Automatic guest upgrade acceptance

Use the same fresh signed loopback lab and prerequisites as the deployment
console test below. Run this sequence separately, starting from an empty lab.

```sh
set -eu
python3 tests/hostlab-bootstrap.py setup
python3 tests/hostlab-console.py setup
bash tests/hostlab-clone-quota.sh
python3 tests/hostlab-deploy.py prepare-automatic
python3 tests/hostlab-deploy.py create container
python3 tests/hostlab-deploy.py create virtual-machine
python3 tests/hostlab-deploy.py automatic-failure
python3 tests/hostlab-deploy.py automatic
```

The quota probe checks native rollback under a cap that prevents a clone.
A newer snapshot must block rollback. The failure test writes to both
volumes after capture, injects private migration writes during isolation,
and verifies that rollback preserves dataset GUIDs and late client writes.
The two-step upgrade must leave project allocation unchanged with one
shutdown point and one routine capture on each volume.

The fixture supplies synthetic attestation properties on local images. The
first dispatch of `automatic` must complete both backups and refuse the mismatched
intermediate revision before changing either root. A new window after
correcting the properties must produce exactly three new recovery points
per guest, one on each root. Check the scheduled job's cached root receipt,
post-upgrade health, catalog and same-window replay. Allow up to one minute
per dispatch for the next civil minute boundary. On a lab with the stub
`incus-host-auto@` unit writing `/run/auto-since`, run
`python3 tests/hostlab-deploy.py stopped-proof` to exercise fleet evidence
with the VM deliberately stopped.

For the rollback interruption test, use the lab immediately after
`automatic` with both guests running. Restore both guests to the intermediate
release, exercise the space checks and inject a failure on the second
volume of each guest. Run this sequence last in a disposable lab.

```sh
python3 tests/hostlab-deploy.py restore container
python3 tests/hostlab-deploy.py restore virtual-machine
python3 tests/hostlab-deploy.py headroom container
python3 tests/hostlab-deploy.py headroom virtual-machine
python3 tests/hostlab-deploy.py automatic-interrupt
```

The final test must leave both guests stopped with no NIC, autostart
disabled and backups blocked. Check that the first volume contains the
late write and the second still contains the isolated write. Discard the
outer test VM with its journals intact.

## Deployment console acceptance

Use a **fresh** nested lab with both Debian aliases, the host tools installed
and the workstation package appended to PATH as above. The following sequence
uses the signed loopback fixture and checks the deployment console end to end.

```sh
set -eu
python3 tests/hostlab-bootstrap.py setup
python3 tests/hostlab-console.py setup
python3 tests/hostlab-deploy.py prepare
for kind in container virtual-machine; do
  python3 tests/hostlab-deploy.py create "$kind"
done
python3 tests/hostlab-deploy.py upgrade
for kind in container virtual-machine; do
  python3 tests/hostlab-deploy.py restore "$kind"
  python3 tests/hostlab-deploy.py explicit "$kind"
  python3 tests/hostlab-deploy.py expired "$kind"
done
for kind in container virtual-machine; do
  python3 tests/hostlab-deploy.py remove "$kind"
done
python3 tests/hostlab-bootstrap.py loss
for kind in container virtual-machine; do
  python3 tests/hostlab-deploy.py recover "$kind"
done
python3 tests/hostlab-deploy.py check
```

For the resource approval drill, start a fresh lab and use the same setup
and create commands with `prepare-limits` in place of `prepare`. Then run
`python3 tests/hostlab-deploy.py reviewed-limits` in place of the upgrade
and restore sequence. The scheduled window must back up both guests and
defer the changed contracts. The manual plan must show both limit changes
and project memory usage. Confirm both guests reach the final release
with the new limits and verified backups. Run
`python3 tests/hostlab-deploy.py failed-limits` to check the over-quota
diagnostic and force an offline health failure after changing both limits.
The container must regain its original limits, root and data. Then run
`python3 tests/hostlab-deploy.py storage-growth` followed by
`python3 tests/hostlab-deploy.py smaller-quotas`. These check both root
types, same-pool quota growth on fast and bulk, ZFS dataset identity,
safe quota reduction and refusal below migration headroom.

The setup fixture supplies a synthetic declared credential and marks three
local fixture versions per kind as imported. The workstation uses real sudo,
OpenSSH and an ephemeral SSH agent with simulated Tailscale and 1Password.
The fixture compares full and incremental previews, temporarily withdraws
one prerequisite and checks that a blocked batch still reports the eligible
peer. The batch runs through systemd after the initiating client exits.
The third release requires the second. Incremental captures must preserve
each service's original full verification timestamp. Expiring the synthetic
receipt forces a full volume read and renews the timestamp. Each
restore changes both markers after the upgrade and verifies the older data and
image together. A bad plan digest must fail before the next rotation's safety
backup. Removal includes restricted writer revocation and signed evidence.
Recovery uses the backup console after the old host and client state have
been quarantined. Check both mounts and the restored markers. Destroy only
this experiment's outer VM after inspection.

The packaged offline tests additionally exercise the command grammar,
verified release selection, batch failure and encrypted Immich signup with
a synthetic endpoint. These tests do not exercise real GitHub imports,
application logins, external vaults, hosted storage or real tailnet access.

## Kafka enrollment acceptance

Use an empty disposable backup-lab VM with the workstation package appended
to PATH. This test uses real OpenSSL, KRaft, Incus, ZFS, SSH and Borg. The
vault client and tailnet are synthetic. The test guest exposes a TCP forward
only on the nested lab bridge. Never import it on a production host.

Build the fixture in the development checkout, one derivation at a time.

```sh
for part in metadata tarball; do
  drv=$(nix path-info --impure --derivation --expr \
    "((builtins.getFlake (\"path:\" + toString ./.)).nixosConfigurations.kafka.extendModules { modules = [ ./tests/kafka-enrollment-guest.nix ]; }).config.system.build.$part")
  nix-store --realise --option max-jobs 1 --option cores 1 "$drv"
done
```

Copy the metadata and rootfs tarballs and the hostlab Python fixtures into
the disposable VM. Inside that VM run the following once.

```sh
python3 tests/hostlab-bootstrap.py setup
python3 tests/hostlab-console.py setup
python3 tests/hostlab-kafka.py meta.tar.xz root.tar.xz
```

The fixture delays Serve for 30 seconds on the first enrolled restart.
Expect one verified capture and eventual success. The final resume test
holds the synthetic identity offline until the bounded check returns pending.
It then restores readiness and verifies the catalog without another capture.
Check for recovery from interrupted guest enrollment, independent host shell enrollment, verified recovery points,
positive and advancing offsets on all seven topics, and a stable cluster across
manual and scheduled password rotations. Old passwords must be rejected. Discard the outer VM after testing.

### Kafka authentication comparison

A disposable two-vCPU, 4 GiB NixOS VM ran Kafka 4.3.1 with one CPU and a
2 GiB memory ceiling. Three SASL/SSL or SSL listeners on loopback shared
one broker, one topic and one partition with synchronous log flushes. The
Rust librdkafka producer used all acknowledgements, zero retries, zero
linger and 10 ms polling. Each round rotated the starting mechanism. A
fresh client requested metadata, published one 1 KiB record, waited for
delivery, then sent another 1,000 records. All 315 trials acknowledged
every record. Discard the first five rounds of each mechanism for timing.

| Mechanism | First acknowledgement median / p95 | Warm batch median / p95 |
| --- | ---: | ---: |
| Direct mTLS trust | 100.06 / 111.54 ms | 51.37 / 63.26 ms |
| OAuth bearer | 97.66 / 110.20 ms | 51.38 / 61.85 ms |
| SCRAM-SHA-512, 8,192 iterations | 103.42 / 114.53 ms | 50.67 / 61.38 ms |

OAuth used a synthetic local signing endpoint. All three listeners
terminated TLS in Kafka to isolate authentication cost. These measurements
exclude Tailscale, production certificate issuance and external issuer
latency. The small timing differences support choosing SCRAM for operational
simplicity. The separate enrollment fixture exercises TLS termination
before Kafka and real broker authorization.

For the managed publisher stress test copy `tests/events/kafka/stress.py`
and `stress-read.py` into the disposable host's /root after enrollment.
Run `python3 /root/stress.py`. This stops timers and injects outages in
the disposable broker. The independent reader checks partition order
and deletion markers.

### Release notifications and durable imports

On a fresh disposable backup lab run the catalog-only test above with the
new deploy-guest package. It uses real Incus imports with a synthetic GitHub
API, including an expired Actions artifact and a missing mirror part.
Run `bash tests/deploy-guest-mirror.sh` in the checkout to test the actual
workflow publication commands against a local GitHub CLI double.

After the managed Kafka enrollment test, copy `tests/hostlab-release.py`
into the disposable host and run `python3 tests/hostlab-release.py`.
The broker fixture supplies synthetic tailnet DNS, Serve and WhoIs.
Exercise the workstation policy editor with a simulated application
capability, cancel an edit, then test a reduced host policy and its
renewal. Check that a health-only T3 observer stays read-only. A synthetic peer directory switches the test node from host publisher
to GitHub runner. Check credential retirement after completion, disconnect and issuer restart. A counting service replaces the
GitHub sync command there. Verify cross-topic writes are denied, foreign
notifications are ignored, queued messages coalesce, a failed scan leaves
the checkpoint untouched, and a restart resumes at the next offset.
Destroy the entire lab after testing. The exercise cannot establish live
GitHub OIDC, tailnet grants, or environment access.

To exercise a populated Kafka upgrade from 5.0.0 to 5.0.1, copy
`tests/hostlab-kafka-migration.sh` and `tests/events/kafka/negative.py` to
an empty disposable nested host. Place the old Kafka metadata and root in
`old-meta.tar.xz` and `old-root.tar.xz`. Name the candidate pair
`metadata.tar.xz` and `rootfs.tar.xz`. Run
`bash hostlab-kafka-migration.sh`. The synthetic guest has no NIC.
The test snapshots its populated volume while stopped, rebuilds the root,
verifies offsets and access for the original host, a second host and GitHub, then restores the original snapshot
and root before checking the old publisher again. Dispose of the lab.

### T3 observer acceptance

Run `nix build path:.#checks.x86_64-linux.event-publisher` for deterministic projection,
multi-host separation, freshness, watch and delivery tests. In the same
synthetic VM after Kafka enrollment acceptance, grow the disposable fast
pool to 18 GiB. Repeat the synthetic image build above with
`nixosConfigurations.t3code` and `tests/t3-observer-guest.nix` to supply
the synthetic peer directory. Copy that metadata and root as `t3-meta.tar.xz`
and `t3-root.tar.xz` in the working directory. Run
`python3 tests/hostlab-observe.py` with the workstation tools on PATH.
The test uses the private test CA and a missing destination thread.
It exercises workstation setup, guest shell rotation, real credentials and denied writes without a live
T3 model session. Discard the disposable VM after testing.

For conversation delivery, use a **fresh disposable VM** in the test project.
Use the pinned T3 server, the observer output of event-publisher, curl,
Git and Python 3 on PATH. Copy the two observe-*.py files to /root.
The fake provider must be the only codex on PATH. Use no real accounts.
The fixture injects synthetic records and resets the observer rate budget.

```sh
cd /root
touch fixture-watch
install -m755 observe-codex.py codex
ln -s "$(command -v t3code)" ./t3code
export PATH=/root:$PATH
mkdir -p /var/lib/t3code/projects/incus-lab /var/lib/t3code/.t3 /var/lib/incus-observe
echo '[]' >/etc/observe-rules.json
git init -q /var/lib/t3code/projects/incus-lab
systemd-run --unit=watchbot --working-directory=/var/lib/t3code/projects/incus-lab \
  --setenv=PATH="$PATH" --setenv=HOME=/root /root/t3code --host 127.0.0.1 \
  --port 3773 --base-dir /var/lib/t3code/.t3 --auto-bootstrap-project-from-cwd --no-browser
# Once the T3 server is ready
python3 observe-threads.py
```

The real T3 MCP queue must keep questions and command approvals pending,
recognize a lost receipt when visible, and avoid replay across client identities.
Exercise closed and missing destinations, a transport outage and the hourly limit.
Discard the whole VM afterwards.

### Protected data migration

On a fresh synthetic backup lab with the Debian aliases and candidate host
tools installed, run `python3 tests/hostlab-service-data.py /nix/store/…-guest-state`
from the checkout. Supply the candidate guest-state package root. The drill
upgrades a populated legacy container, compares ZFS GUIDs and markers,
creates a VirtioFS VM with protected data, then simulates local loss and
checks independent Borg restores for both. It consumes the disposable lab.

## Service-owned data excluded from Borg

On a fresh nested backup lab with the Debian container and VM aliases, run
`python3 tests/hostlab-unbacked.py`. The fixture enrolls each synthetic service,
grows and reduces its data quota, and checks that two successive upgrades
leave only the latest complete shutdown set. It then deletes that synthetic
set to exercise the earlier safety backup plan. Service removal and a fresh
restore must preserve the original data filesystem GUID and later file.
On a clean lab, add `--local` to exercise local rollback and retention of
newer data instead. Use a separate clean lab for `tests/hostlab-service-data.py`, which exercises
protected data and legacy recovery.

## Moving owned volumes

Run `python3 tests/hostlab-pools.py` on a clean nested backup lab with
the Debian aliases and candidate host tools. This drill uses a container
and a VirtioFS VM. It moves populated filesystems, checks markers and
retained source GUIDs, then drops the synthetic shutdown set to verify
the earlier archive targets the pre-move pools. It also exercises cold
recovery from the most recent archives on both fast and bulk.
On a separate clean lab use `--local` to move an unbacked data disk
with its primary and verify local paired rollback preserves later writes.
