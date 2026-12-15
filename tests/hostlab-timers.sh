#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab ]]
active_timer=
dropin=
cleanup() {
  if [[ -n $active_timer ]]; then systemctl stop "$active_timer"; fi
  if [[ -n $dropin ]]; then rm -f "$dropin"; fi
  systemctl daemon-reload
}
trap cleanup EXIT
for name in backup-guests backup-guests-verify backup-guests-maintain; do
  active_timer="$name.timer"
  if systemctl is-active --quiet "$active_timer"; then exit 1; fi
  before=$(systemctl show "$name.service" -p ExecMainStartTimestampMonotonic --value)
  dropin="/run/systemd/system/$active_timer.d/acceptance.conf"
  [[ ! -e $dropin ]]
  mkdir -p "$(dirname "$dropin")"
  printf '[Timer]\nOnCalendar=\nOnActiveSec=2s\nRandomizedDelaySec=0\nAccuracySec=1s\nPersistent=false\n' >"$dropin"
  systemctl daemon-reload
  systemctl start "$active_timer"
  triggered=false
  for _ in {1..180}; do
    after=$(systemctl show "$name.service" -p ExecMainStartTimestampMonotonic --value)
    state=$(systemctl show "$name.service" -p ActiveState --value)
    if [[ $after != "$before" && $state == inactive ]]; then triggered=true; break; fi
    [[ $state != failed ]]
    sleep 1
  done
  [[ $triggered == true && $(systemctl show "$name.service" -p Result --value) == success ]]
  cleanup
  printf '%s triggered its oneshot successfully\n' "$active_timer"
done
active_timer='' dropin=''
