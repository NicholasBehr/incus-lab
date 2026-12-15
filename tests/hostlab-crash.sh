#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 2 ]]
runner=$1 capture=$2
root=/var/lib/incus-backup/journals
for fault in before-stop after-stop after-snapshot-1 after-snapshot-2 before-start after-start; do
  point="backup-guests-crash-$fault-$$"
  if HOSTLAB_CAPTURE_FAULT="$fault" "$capture" hostlab-app "$root" "$point"; then
    echo 'fault did not interrupt capture' >&2; exit 1
  else
    [[ $? == 99 ]]
  fi
  journal="$root/prod-hostlab-app-$point/state.json"
  phase=$(jq -r .phase "$journal")
  if [[ $phase == quiescing ]]; then
    if systemctl start backup-guests.service; then echo 'partial capture accepted' >&2; exit 1; fi
    "$runner" abandon-capture hostlab-app "$point"
    [[ $(jq -r .phase "$journal") == abandoned ]]
    # Explicitly remove only this test's rejected snapshots after proving recovery.
    for pool_role in fast:persist bulk:persist-data; do
      pool=${pool_role%%:*} role=${pool_role#*:}
      if incus storage volume snapshot list "$pool" "hostlab-app-$role" --project prod --format json |
        jq -e --arg name "hostlab-app-$role/$point" 'any(.[]; .name == $name)' >/dev/null; then
        incus storage volume snapshot delete "$pool" "hostlab-app-$role" "$point" --project prod
      fi
    done
  else
    [[ $phase == snapshotted ]]
    systemctl start backup-guests.service
    [[ $(jq -r .phase "$journal") == cleaned ]]
  fi
  [[ $(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-app") | .status') == Running ]]
  printf 'recovered %s\n' "$fault"
done
work=$(mktemp -d)
# shellcheck disable=SC2016 # Expanded by the guest/child shell.
"$runner" with-lock -- sh -c 'echo $$ >"$1/child"; exec sleep 90' sh "$work" &
parent=$!
for _ in {1..100}; do [[ -s $work/child ]] && break; sleep 0.1; done
[[ -s $work/child ]]
child=$(cat "$work/child")
if "$runner" with-lock -- true; then exit 1; fi
kill -KILL "$parent"
wait "$parent" 2>/dev/null || true
if "$runner" with-lock -- true; then echo 'orphan lifecycle lost its lock' >&2; exit 1; fi
kill "$child"
# The inherited process lock eventually releases, but the durable lifecycle
# marker must continue blocking backups until an explicit reconciliation.
operation=$(jq -r .id "$root/.lifecycle")
if "$runner" resolve-lifecycle wrong-id; then exit 1; fi
if systemctl start backup-guests.service; then echo 'orphan lifecycle accepted' >&2; exit 1; fi
for _ in {1..100}; do
  if "$runner" resolve-lifecycle "$operation"; then break; fi
  sleep 0.1
done
"$runner" with-lock -- true
if "$runner" with-lock -- false; then exit 1; fi
if "$runner" with-lock -- true; then exit 1; fi
"$runner" resolve-lifecycle "$(jq -r .id "$root/.lifecycle")"
"$runner" with-lock -- true
rm -rf "$work"
printf 'lifecycle exclusion survives supervisor death and requires durable reconciliation\n'
