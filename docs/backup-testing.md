# Disposable NixOS backup host lab

The outer Incus `test` project runs a disposable NixOS VM. Inside it, this
repository's `backup-lab` host configuration runs Incus with synthetic `prod`
services. Its `fast` and `bulk` pools are loop backed ZFS pools on the VM's
ext4 root disk. The nested bridge uses `10.78.0.0/24` so it does not collide
with the outer test network. No production instance, pool, credential, or Borg
repository is used. The production backup timer stays disabled.

From the repository root, launch a public NixOS VM and copy this branch into it:

```sh
hostlab=codex-nixos-hostlab
incus launch images:nixos/26.11 "lab-test:$hostlab" --vm --project test \
  -c limits.cpu=2 -c limits.memory=4GiB -c security.nesting=true \
  -d root,size=30GiB
tar -czf /tmp/incus-lab-hostsrc.tar.gz --exclude=.git --exclude=target .
incus file push /tmp/incus-lab-hostsrc.tar.gz "lab-test:$hostlab/root/source.tar.gz" --project test
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  mkdir -p /root/incus-lab
  tar -xzf /root/source.tar.gz -C /root/incus-lab
  nixos-rebuild boot --install-bootloader --flake path:/root/incus-lab#backup-lab
'
incus restart "lab-test:$hostlab" --project test
```

The reboot is necessary when the public image has a different kernel.
Activating the configuration before reboot can make the Incus preseed fail
because the old kernel has no matching ZFS module. Verify the new host:

```sh
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  hostname
  systemctl is-active incus incus-preseed
  zpool list -o name,size,health
  incus project list
  incus storage list
  systemctl is-enabled incus-backup.timer || true
'
```

The expected host name is `incus-backup-lab`; both services are active; `fast`
and `bulk` are online ZFS pools; `prod` and `test` exist; and the backup timer
is absent. Create the synthetic container and VirtioFS VM:

```sh
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  touch /etc/incus-backup-synthetic-host-lab
  for name in hostlab-app hostlab-vm; do
    incus storage volume create fast "${name}-persist" size=512MiB --project prod
    incus storage volume create bulk "${name}-persist-data" size=512MiB --project prod
  done
  incus init images:debian/13 hostlab-app --project prod \
    -c limits.cpu=1 -c limits.memory=512MiB -d root,size=4GiB
  incus config device add hostlab-app persist disk pool=fast \
    source=hostlab-app-persist path=/persist --project prod
  incus config device add hostlab-app persist-data disk pool=bulk \
    source=hostlab-app-persist-data path=/persist-data --project prod
  incus start hostlab-app --project prod
  incus init images:debian/13 hostlab-vm --vm --project prod \
    -c limits.cpu=1 -c limits.memory=1GiB -d root,size=6GiB
  incus config device add hostlab-vm persist disk pool=fast \
    source=hostlab-vm-persist path=/persist io.bus=virtiofs --project prod
  incus config device add hostlab-vm persist-data disk pool=bulk \
    source=hostlab-vm-persist-data path=/persist-data io.bus=virtiofs --project prod
  incus start hostlab-vm --project prod
  for name in hostlab-app hostlab-vm; do
    for n in $(seq 1 30); do
      if incus exec "$name" --project prod -- true >/dev/null 2>&1; then break; fi
      sleep 2
    done
    incus exec "$name" --project prod -- sh -c \
      "printf before > /persist/marker; printf secondary-before > /persist-data/marker"
  done
  cd /root/incus-lab/packages/incus-backup
  cargo build --locked --examples
'
```

For each fixture, capture the two volumes and run the encrypted Borg archive
and fresh-volume restore exercise. The VM exercise deletes its original
synthetic VM and volumes after verifying the archive. The test script removes
only the fresh recovered fixture, leaving the archive and journal for inspection.

```sh
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  binary=/root/incus-lab/packages/incus-backup/target/debug/examples
  for name in hostlab-app hostlab-vm; do
    kind=container
    if [ "$name" = hostlab-vm ]; then kind=virtual-machine; fi
    point="incus-backup-${name}-nixos"
    journal="/var/lib/incus-backup-${name}-nixos"
    "$binary/capture-hostlab" "$name" "$journal" "$point"
    bash /root/incus-lab/tests/nested-host-borg.sh \
      "$binary/archive-hostlab" "$point" "$journal" "$name" "$kind"
  done
'
```

Both fixture types passed on the NixOS host: the restored guest read the
pre-capture markers, and `/persist-data` was restored from `bulk` onto `fast`.
The archive script currently assumes that fixture layout.

The Rust staging adapter was also exercised on this NixOS host. Use a fresh
recovery point and journal directory after the earlier exercise:

```sh
incus exec "lab-test:$hostlab" --project test -- sh -ec '
  binary=/root/incus-lab/packages/incus-backup/target/debug/examples
  point=incus-backup-managed-nixos
  journal=/var/lib/incus-backup-managed-nixos
  "$binary/capture-hostlab" hostlab-app "$journal" "$point"
  export BORG_PASSPHRASE=synthetic-only-hostlab-passphrase
  export BORG_BASE_DIR=/var/tmp/incus-backup-synthetic-borg-state
  "$binary/archive-managed-hostlab" "$journal" \
    /run/incus-backup-managed-app /var/tmp/incus-backup-rust-borg hostlab-app
  test ! -e /run/incus-backup-managed-app
'
```

This passed: the archive contained the pre-capture marker and the temporary
mounts were removed. A further test left a read only mount to an older
snapshot in the stage directory. The adapter rejected it without unmounting
it. Replacing it with the journal's exact snapshot allowed the retry to clear
the stale stage and complete the archive.

A synthetic Borg SSH server was then created as a Debian container in the
nested `test` project. It ran `openssh-server` and Borg 1.4 with a dedicated
`borg` user and an authorized key forced to
`borg serve --restrict-to-path /home/borg`. The NixOS host pinned the server's
Ed25519 host key from Incus, then used `BORG_RSH` with `BatchMode=yes`,
`IdentitiesOnly=yes`, and strict host checking. It initialized a `repokey`
encrypted repository over SSH. A fresh `hostlab-app` recovery point was
archived through `archive-managed-hostlab` to `borg@10.78.0.3:repo`; Borg
extracted both marker files from the remote archive successfully. The SSH key,
passphrase, server, and repository were synthetic. Production credential
provisioning, retention, database recovery, and capture crash injection remain
open gates.

The full `incus-backup run` command was then tested against the same SSH
repository. It archived the running `hostlab-app`, restored both markers from
the new archive, left the service running, and removed the staging mounts. A
complete but unarchived recovery point was created with `capture-hostlab` in
`/var/lib/incus-backup/journals`; the next `run` archived that point exactly
once without taking an additional snapshot. A plaintext Borg repository was
rejected during preflight, before any new journal or service stop.

A VM-only NixOS overlay enabled `services.incusBackup` with the synthetic
`ssh://borg@10.78.0.3/./repo` URL and three files under `/root`: a passphrase,
an SSH private key, and a pinned `known_hosts` file. Its timer was excluded
from `timers.target`, and `systemctl start incus-backup.service` exercised the
real oneshot. The generated unit loaded the files with `LoadCredential=` and
passed only credential paths to Borg and SSH. The first run passed for the
running fast/bulk service. A second synthetic container, `hostlab-stopped`,
used both `/persist` and `/persist-data` on `fast` and was stopped before the
next run. That run exposed that Incus unmounts stopped guests' custom volumes;
its complete snapshots remained journaled. After dataset resolution was fixed,
the following run archived the pending point, restored both marker files, and
left `hostlab-stopped` stopped. It also archived the running service. The
repository's committed `backup-lab` configuration still disables the timer.

A PostgreSQL 17 container, `hostlab-db`, then ran with its data directory at
`/persist-data/postgresql` on `bulk` and `/persist` on `fast`. The database
`appdb` contained row `A` when `systemctl start incus-backup.service` took the
backup. After the service resumed, the row was updated to `B`. The archived
volumes were extracted and copied into new `fast` volumes attached to a fresh
`hostlab-db-recovered` container. With its PostgreSQL cluster stopped, the
fresh data directory was replaced by the archived one. The recovered cluster
started and returned `A`, while the original returned `B`; the restored
`/persist/marker` read `db-primary`. The test demonstrates clean shutdown
recovery and moving data from `bulk` to `fast` without using the original
instance or volumes.

The VM-only overlay then activated the `incus-backup-verify.service` unit with
the same synthetic systemd credentials while keeping both timers disabled.
`systemctl start incus-backup-verify.service` completed successfully against
the SSH repository, and the unit logged `Borg repository data verified`.
Local Borg tests also exercise the full data check on an encrypted archive
and reject an unencrypted repository. The Nix timer assertion and formatting
checks passed in the lab VM. No production repository has been checked.

Remove the outer VM when the test is complete:

```sh
incus delete "lab-test:$hostlab" --force --project test
```
