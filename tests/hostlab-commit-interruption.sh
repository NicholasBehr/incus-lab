#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 2 ]]
capture=$1 interrupt=$2
root=/var/lib/incus-backup/journals
point="backup-guests-commit-$(date +%s)-$$"
"$capture" hostlab-app "$root" "$point"
export BORG_REPO=ssh://borg@10.78.0.3/./repo
export BORG_PASSCOMMAND='cat /root/borg-passphrase'
export BORG_RSH='ssh -i /root/borg-backup-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts'
export BORG_BASE_DIR=/var/cache/incus-backup/borg
BORG_HOST_ID="$(hostname)@$(cat /etc/machine-id)"
export BORG_HOST_ID
export BORG_SECURITY_DIR=/var/lib/incus-backup/borg-security
install -d -m 700 /run/incus-backup
if "$interrupt"; then exit 1; else [[ $? == 99 ]]; fi
journal="$root/prod-hostlab-app-$point/state.json"
[[ $(jq -r .phase "$journal") == archived ]]
findmnt --mountpoint /run/incus-backup/hostlab-app/volumes/persist >/dev/null
systemctl start backup-guests.service
[[ $(jq -r .phase "$journal") == cleaned ]]
[[ ! -e /run/incus-backup/hostlab-app ]]
printf 'post-commit process death replayed verified cleanup and removed stale staging mounts\n'
