#!/usr/bin/env bash
# Synthetic recovery-export fixture for the disposable benchmark VM.
set -euo pipefail
test "$(hostname -s)" = backup-guests-lab
test "$(jq -r .BORG_REPO /etc/backup-guests-environment.json)" = ssh://borg@10.78.0.3/./repo
test ! -L /etc/backup-guests-recovery.json
test ! -L /persist
test -e /etc/incus-backup-synthetic-host-lab
test ! -e /etc/backup-guests-recovery.json
if mountpoint -q /persist; then exit 1; fi
umask 077
mkdir -p /persist
test -z "$(ls -A /persist)"
mount -t tmpfs -o size=4m,mode=700 bench-persist /persist
mkdir /persist/bench
cp /root/borg-backup-key /persist/bench/append-only-key
cp /root/borg-backup-key.pub /persist/bench/append-only-key.pub
cp /root/borg-passphrase /persist/bench/passphrase
printf "ssh://borg@10.78.0.3/./repo\n" >/persist/bench/repository
printf "10.78.0.3 " >/persist/bench/known-hosts
incus exec borg-server --project test -- cat /etc/ssh/ssh_host_rsa_key.pub >>/persist/bench/known-hosts
echo '{"identity":{"project":"","service":"backup-guests-lab","instance_type":"host","persistence_source":"bench-persist"},"state_dir":"/persist/bench","binary":"/run/current-system/sw/bin/ssh-keygen"}' >/etc/backup-guests-recovery.json
