#!/usr/bin/env bash
# Run prepare, gracefully reboot the outer lab VM, then run verify.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 2 ]]
action=$1 capture=$2
marker=/var/lib/incus-backup/reboot-acceptance
root=/var/lib/incus-backup/journals
case "$action" in
  prepare)
    [[ ! -e $marker ]]
    point="backup-guests-reboot-$(date +%s)"
    if HOSTLAB_CAPTURE_FAULT=before-start "$capture" hostlab-app "$root" "$point"; then exit 1; else [[ $? == 99 ]]; fi
    journal="$root/prod-hostlab-app-$point/state.json"
    [[ $(jq -r .phase "$journal") == snapshotted ]]
    printf '%s\n%s\n' "$journal" "$(cat /proc/sys/kernel/random/boot_id)" >"$marker"
    sync
    ;;
  verify)
    mapfile -t expected <"$marker"
    [[ $(cat /proc/sys/kernel/random/boot_id) != "${expected[1]}" ]]
    [[ $(jq -r .phase "${expected[0]}") == snapshotted ]]
    systemctl start backup-guests.service
    [[ $(jq -r .phase "${expected[0]}") == cleaned ]]
    [[ $(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-app") | .status') == Running ]]
    [[ $(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-stopped") | .status') == Stopped ]]
    rm "$marker"
    printf 'host reboot preserved complete recovery point; replay resumed app and retained stopped service state\n'
    ;;
  *) exit 1 ;;
esac
