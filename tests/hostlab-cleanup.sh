#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab ]]
root=/var/lib/incus-backup/journals
systemctl start backup-guests.service
for journal in "$root"/*/state.json; do
  phase=$(jq -r .phase "$journal")
  if [[ $phase == abandoned ]]; then continue; fi
  [[ $phase == cleaned ]]
  project=$(jq -r .project "$journal")
  while IFS=$'\t' read -r pool volume snapshot; do
    if ! incus storage volume list "$pool" --project "$project" --format json |
      jq -e --arg name "$volume" 'any(.[]; .name == $name)' >/dev/null; then
      continue # Destructive restore tests intentionally removed these originals.
    fi
    incus storage volume snapshot list "$pool" "$volume" --project "$project" --format json |
      jq -e --arg name "$volume/$snapshot" 'all(.[]; .name != $name)' >/dev/null
  done < <(jq -r '.snapshots[] | [.pool,.volume,.snapshot] | @tsv' "$journal")
done
[[ $(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-stopped") | .status') == Stopped ]]
before=$(find "$root" -name state.json | wc -l)
dropin=/run/systemd/system/backup-guests.service.d/capacity-test.conf
[[ ! -e $dropin ]]
cleanup() { rm -f "$dropin"; systemctl daemon-reload; systemctl reset-failed backup-guests.service; }
trap cleanup EXIT
mkdir -p "$(dirname "$dropin")"
printf '[Service]\nEnvironment=INCUS_BACKUP_MIN_FREE_BYTES=18446744073709551615\n' >"$dropin"
systemctl daemon-reload
if systemctl start backup-guests.service; then echo 'capacity failure not enforced' >&2; exit 1; fi
[[ $(find "$root" -name state.json | wc -l) == "$before" ]]
journalctl -u backup-guests.service -n 10 --no-pager | grep -q 'insufficient space'
[[ $(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-app") | .status') == Running ]]
printf 'archived snapshots cleaned; stopped state preserved; low capacity rejected before capture\n'
