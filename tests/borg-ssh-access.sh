#!/usr/bin/env bash
set -euo pipefail
umask 077
[[ -f /etc/incus-backup-synthetic-host-lab ]]
[[ $# == 4 ]] || { echo 'usage: borg-ssh-access.sh SERVER BACKUP_KEY MAINTENANCE_KEY KNOWN_HOSTS' >&2; exit 2; }
server=$1 backup_key=$2 maintenance_key=$3 known_hosts=$4
repo_name="access-test-$$"
export BORG_REPO="ssh://borg@$server/./$repo_name"
export BORG_PASSPHRASE=synthetic-only-access-test
work=$(mktemp -d)
export BORG_BASE_DIR="$work/borg"
ssh_options="-o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=$known_hosts"
maintenance() { export BORG_RSH="ssh -i $maintenance_key $ssh_options"; }
backup() { export BORG_RSH="ssh -i $backup_key $ssh_options"; }
cleanup() {
  maintenance
  BORG_DELETE_I_KNOW_WHAT_I_AM_DOING=YES borg delete "$BORG_REPO" || true
  rm -rf "$work"
}
trap cleanup EXIT
maintenance
borg init --encryption=repokey "$BORG_REPO"
dd if=/dev/urandom of="$work/payload" bs=1M count=8 status=none
cd "$work"
backup
borg create --compression none "$BORG_REPO::fixture-1" payload
borg extract --stdout "$BORG_REPO::fixture-1" payload | cmp payload -
borg create --compression none "$BORG_REPO::fixture-2" payload
# Append-only protects committed segment data, not archive manifest visibility.
segments() {
  # shellcheck disable=SC2016 # Expanded by the guest shell.
  incus exec borg-server --project test -- sh -c 'find "$1/data" -type f -exec sha256sum {} + | sort' sh "/home/borg/$repo_name"
}
segments > before
borg prune --keep-last=1 --glob-archives 'fixture-*' "$BORG_REPO"
test "$(borg list --short "$BORG_REPO")" = fixture-2
borg compact "$BORG_REPO"
segments > after
test -z "$(comm -23 before after)"
if BORG_DELETE_I_KNOW_WHAT_I_AM_DOING=YES borg delete "$BORG_REPO" >delete.log 2>&1; then
  echo 'append-only key unexpectedly deleted repository' >&2
  exit 1
fi
maintenance
borg check --verify-data "$BORG_REPO"
borg compact "$BORG_REPO"
segments > compacted
if cmp -s before compacted; then
  echo 'maintenance compaction did not reclaim deleted data' >&2
  exit 1
fi
printf 'append-only prune preserves committed segments; full-access compaction reclaims them; repository deletion denied\n'
