# Disposable NixOS backup host lab

The outer Incus `test` project runs a disposable NixOS VM containing this
repository's `tests/backup-lab-host.nix` configuration. Its inner `prod` workloads and
Borg credentials are entirely synthetic. Loop-backed ZFS pools (`fast` 8 GiB,
`bulk` 4 GiB) sit on the VM's ext4 disk. The nested bridge uses `10.78.0.0/24`,
separate from the outer `10.77.0.0/24` network. No production access is needed.

The lab declares the same backup module as production, with synthetic credential
paths and repository URL. All three timers are
excluded from `timers.target`; tests start units explicitly. The production
host still has backup disabled. The marker in `/etc` identifies this disposable
host, and privileged test scripts refuse to run without it.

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
`reference-vm-image` and `reference-vm-metadata` from the flake, or run **Build guest** on `main` once for each reference guest. Verify their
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
