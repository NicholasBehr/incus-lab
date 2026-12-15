#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab ]]
root=/var/lib/incus-backup/journals
work=$(mktemp -d)
incus list --project prod --format json | jq -S '[.[] | {name,status}] | sort_by(.name)' >"$work/before"
find "$root" -name state.json | sort >"$work/journals"
cleanup() {
  incus start borg-server --project test || true
  systemctl reset-failed backup-guests.service
  rm -rf "$work"
}
trap cleanup EXIT
incus stop borg-server --project test --timeout 30
if systemctl start backup-guests.service; then echo 'backup accepted unavailable repository' >&2; exit 1; fi
incus list --project prod --format json | jq -S '[.[] | {name,status}] | sort_by(.name)' >"$work/after"
cmp "$work/before" "$work/after"
find "$root" -name state.json | sort >"$work/after-journals"
cmp "$work/journals" "$work/after-journals"
printf 'repository outage rejected without changing service states or creating recovery points\n'
