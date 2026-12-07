# Disposable NixOS backup host lab

The outer Incus `test` project runs a disposable NixOS VM containing this
repository's `hosts/backup-lab` configuration. Its inner `prod` workloads and
Borg credentials are entirely synthetic. Loop-backed ZFS pools (`fast` 8 GiB,
`bulk` 4 GiB) sit on the VM's ext4 disk. The nested bridge uses `10.78.0.0/24`,
separate from the outer `10.77.0.0/24` network. No production access is needed.

The lab declares the same backup module as production, with synthetic credential
paths, repository URL and separate maintenance key. All three timers are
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
incus image copy images:debian/13 local: --project prod --alias hostlab-container
incus image copy images:debian/13 local: --project prod --alias hostlab-vm --vm
cimage=$(incus image list --project prod --format json | jq -r '.[] | select(any(.aliases[]; .name == "hostlab-container")) | .fingerprint')
vimage=$(incus image list --project prod --format json | jq -r '.[] | select(any(.aliases[]; .name == "hostlab-vm")) | .fingerprint')
cd /root/incus-lab
bash tests/hostlab-setup.sh "$cimage"
cargo build --locked --manifest-path packages/incus-backup/Cargo.toml --examples
runner=$(systemctl show incus-backup.service -p ExecStart --value | sed -n 's/.*path=\([^ ;]*\).*/\1/p')
capture=/root/incus-lab/packages/incus-backup/target/debug/examples/capture-hostlab
```

Setup refuses existing instances or credentials. It creates `hostlab-app` and
`hostlab-db` with fast/bulk volumes, `hostlab-stopped` with fast/fast volumes,
and `borg-server` in nested test at `10.78.0.3`. The `hostlab-db` base fixture is
an ordinary container; database recovery is exercised by the full-restore
SQLite probe. The separate PostgreSQL experiment recorded below installed a
real PostgreSQL cluster explicitly. Setup pins the server key by reading it
through Incus, generates disposable SSH keys, forces append-only access for the
backup key and normal restricted Borg access for maintenance, and initializes
an encrypted repository. No 1Password or production secrets are needed.

## Acceptance commands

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
bash tests/hostlab-commit-interruption.sh "$capture" packages/incus-backup/target/debug/examples/interrupt-archive-hostlab
bash tests/hostlab-full-restore.sh container "$cimage" tests/guest-storage-probe.py
bash tests/hostlab-full-restore.sh virtual-machine "$vimage" tests/guest-storage-probe.py
bash tests/hostlab-dedup.sh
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

## Built reference images

Build `reference-container-image`, `reference-container-metadata`,
`reference-vm-image` and `reference-vm-metadata` from the flake, or dispatch CI
with `stage_service_images=true` and download both artifacts. Verify their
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

## Evidence and cleanup

The [acceptance ledger](backup-acceptance.md) distinguishes executed tests from
outstanding gates. Earlier manual tests also restored PostgreSQL 17: row `A`
was captured on bulk, the original advanced to `B`, and a fresh container
restored on fast returned `A` while the original still returned `B`. This was
a clean-shutdown database restore, not an online database snapshot.

All fixture names and credentials are synthetic. Failed journals intentionally
remain for inspection, and abandoned partial snapshots require an explicit
cleanup decision. To discard the entire lab after collecting evidence, delete
only its outer test VM:

```sh
incus delete "lab-test:$hostlab" --force --project test
```
