# Disposable backup host lab

The live host-side exercise runs inside a VM in the outer Incus `test` project.
Its inner `prod` project contains synthetic services only. It needs no access
to the actual production project, storage, tailnet, or Borg repository.

Use a Debian 13 VM image with an Incus guest agent. The commands below use
`lab-test` as the outer remote and `hostlab` as a shell variable. Run them from
the repository root; replace the image fingerprint with a currently available
test-project VM image. The test VM uses up to 3 GiB RAM and a 24 GiB root disk.

```sh
hostlab=codex-hostlab-$(date +%s)
incus launch lab-test:VM_IMAGE_FINGERPRINT "lab-test:$hostlab" --vm \
  -c limits.cpu=2 -c limits.memory=3GiB -c security.nesting=true \
  -d root,size=24GiB --project test
incus exec "lab-test:$hostlab" --project test -- env DEBIAN_FRONTEND=noninteractive sh -ec \
  'apt-get update -qq; apt-get install -y -qq linux-headers-$(uname -r) zfs-dkms zfsutils-linux borgbackup incus cargo rustc'
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  modprobe zfs
  systemctl enable --now incus.socket
  incus admin init --auto --storage-backend=zfs --storage-create-loop=3 --storage-pool=fast
  incus storage create bulk zfs size=3GiB
  incus storage set fast size 8GiB
  incus project create prod -c features.images=true -c features.storage.volumes=true
  incus profile device add default root disk pool=fast path=/ --project prod
  incus profile device add default eth0 nic network=incusbr0 name=eth0 --project prod
  touch /etc/incus-backup-synthetic-host-lab
'
```

Create synthetic inner container and VM fixtures. The nested VM needs a 6 GiB
root disk. The outer VM's ZFS pool is thin provisioned; monitor its free space
with `zpool list`.

```sh
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  for name in hostlab-app hostlab-vm; do
    incus storage volume create fast "${name}-persist" size=512MiB --project prod
    incus storage volume create bulk "${name}-persist-data" size=512MiB --project prod
  done
  incus init images:debian/13 hostlab-app --project prod -c limits.cpu=1 -c limits.memory=512MiB
  incus config device add hostlab-app persist disk pool=fast source=hostlab-app-persist path=/persist --project prod
  incus config device add hostlab-app persist-data disk pool=bulk source=hostlab-app-persist-data path=/persist-data --project prod
  incus start hostlab-app --project prod
  incus init images:debian/13 hostlab-vm --vm --project prod \
    -c limits.cpu=1 -c limits.memory=1GiB -d root,size=6GiB
  incus config device add hostlab-vm persist disk pool=fast source=hostlab-vm-persist path=/persist io.bus=virtiofs --project prod
  incus config device add hostlab-vm persist-data disk pool=bulk source=hostlab-vm-persist-data path=/persist-data io.bus=virtiofs --project prod
  incus start hostlab-vm --project prod
  for n in $(seq 1 30); do
    if incus exec hostlab-vm --project prod -- true >/dev/null 2>&1; then break; fi
    sleep 2
  done
  for name in hostlab-app hostlab-vm; do
    incus exec "$name" --project prod -- sh -ec \
      "printf before > /persist/marker; printf secondary-before > /persist-data/marker"
  done
'
```

Transfer and build the test-only Rust examples in the VM:

```sh
tar -czf /tmp/incus-backup-source.tar.gz --exclude=target -C packages/incus-backup .
incus file push /tmp/incus-backup-source.tar.gz "lab-test:$hostlab/root/source.tar.gz" --project test
incus file push tests/nested-host-borg.sh "lab-test:$hostlab/root/nested-host-borg.sh" --project test
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  mkdir -p /root/incus-backup-src
  tar -xzf /root/source.tar.gz -C /root/incus-backup-src
  cd /root/incus-backup-src
  cargo build --locked --examples
'
```

For a fixture named `hostlab-vm`, run one recovery point as follows. Use
`hostlab-app` and `container` for the container case. The script creates a
disposable encrypted local Borg repository, mounts the Incus-owned ZFS
snapshots read-only, extracts the archive, and restores into fresh volumes.
For the VM case it deletes the original synthetic guest and volumes after the
archive is verified, then starts the fresh VM with the secondary volume on
`fast`.

```sh
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  /root/incus-backup-src/target/debug/examples/capture-hostlab \
    hostlab-vm /var/lib/incus-backup-hostlab-vm-1 incus-backup-hostlab-vm-1
  bash /root/nested-host-borg.sh \
    /root/incus-backup-src/target/debug/examples/archive-hostlab \
    incus-backup-hostlab-vm-1 /var/lib/incus-backup-hostlab-vm-1 \
    hostlab-vm virtual-machine
'
```

Use a fresh recovery-point name and journal directory on each run. The test
script only deletes its own restored fixture. When finished, delete the outer
VM from the `test` project:

```sh
incus delete "lab-test:$hostlab" --force --project test
```

This exercise has run successfully for a container and a VirtioFS VM. CI runs
the Rust tests with disposable local Borg repositories; the nested Incus and
ZFS exercise currently requires this manual test environment. The synthetic
SSH Borg server, database workloads, full metadata verification, and crash
injection are still outstanding.
