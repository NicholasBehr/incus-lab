#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab ]]
export BORG_REPO=ssh://borg@10.78.0.3/./repo
export BORG_PASSCOMMAND='cat /root/borg-passphrase'
export BORG_RSH='ssh -i /root/borg-backup-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts'
export BORG_BASE_DIR=/var/cache/incus-backup/borg
work=$(mktemp -d)
cleanup() {
  for name in hostlab-app hostlab-db; do
    incus exec "$name" --project prod -- rm -f /persist/dedup-acceptance
  done
  rm -rf "$work"
}
for name in hostlab-app hostlab-db; do
  incus exec "$name" --project prod -- test ! -e /persist/dedup-acceptance
done
trap cleanup EXIT
dd if=/dev/urandom of="$work/payload" bs=1M count=8 status=none
for name in hostlab-app hostlab-db; do
  incus file push "$work/payload" "$name/persist/dedup-acceptance" --project prod
done
latest_archive() {
  local name=$1 point
  point=$(find /var/lib/incus-backup/journals -path "*/prod-$name-incus-backup-[0-9]*/state.json" | sort | tail -1)
  [[ $(jq -r .phase "$point") == cleaned ]]
  printf '%s--prod--%s--%s\n' "$(hostname -s)" "$name" "$(jq -r .recovery_point "$point")"
}
size() { borg info --json "$BORG_REPO::$1" | jq -r '.archives[0].stats.deduplicated_size'; }
before_size=$(borg info --json "$BORG_REPO" | jq -r .cache.stats.unique_csize)
systemctl start incus-backup.service
first=$(latest_archive hostlab-app)
second=$(latest_archive hostlab-db)
first_size=$(size "$first")
second_size=$(size "$second")
after_size=$(borg info --json "$BORG_REPO" | jq -r .cache.stats.unique_csize)
growth=$((after_size - before_size))
# borg info computes current unique bytes, so shared chunks count toward
# neither archive's unique size after both services reference them.
[[ $growth -gt 7000000 && $growth -lt 12000000 ]]
[[ $first_size -lt 2000000 && $second_size -lt 2000000 ]]
systemctl start incus-backup.service
repeat=$(latest_archive hostlab-app)
[[ $repeat != "$first" ]]
repeat_size=$(size "$repeat")
[[ $repeat_size -lt 2000000 ]]
printf 'repository growth=%s; unique bytes first=%s, second service=%s, repeated service=%s\n' "$growth" "$first_size" "$second_size" "$repeat_size"
