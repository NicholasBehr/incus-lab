#!/usr/bin/env bash
# Exercise the production socket client with controlled API failures.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 1 ]]
runner=$1
work=/run/hostlab-incus-failure
dropin=/run/systemd/system/backup-guests.service.d/backend-test.conf
[[ ! -e $work && ! -e $dropin ]]
mkdir -m 700 "$work"
fixture=$(dirname "$0")/incus-fixture.py
cleanup() {
  if [[ -n ${server:-} ]]; then kill "$server" || true; fi
  rm -f "$dropin"
  systemctl daemon-reload
  rm -rf "$work"
}
trap cleanup EXIT
for mode in stop start; do
  python3 "$fixture" "$work/$mode" "$mode" >"$work/$mode.log" 2>&1 &
  server=$!
  for _ in {1..100}; do
    [[ -S $work/$mode ]] && break
    sleep 0.05
  done
  [[ -S $work/$mode ]]
  mkdir -p "$(dirname "$dropin")"
  printf '[Service]\nBindReadOnlyPaths=%s:/var/lib/incus/unix.socket\n' "$work/$mode" >"$dropin"
  systemctl daemon-reload
  if systemctl start backup-guests.service; then echo 'injected backend error was hidden' >&2; exit 1; fi
  # shellcheck disable=SC2016 # Expanded in the child shell.
  journal=$(find /var/lib/incus-backup/journals -path '*/prod-hostlab-app-*/state.json' -exec sh -c 'phase=$(jq -r .phase "$1"); case "$phase" in quiescing|snapshotted) printf "%s\n" "$1" ;; esac' sh {} \;)
  [[ -n $journal && $(printf '%s\n' "$journal" | wc -l) == 1 ]]
  kill "$server"
  wait "$server" || true
  unset server
  phase=$(jq -r .phase "$journal")
  status=$(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-app") | .status')
  rm -f "$dropin"
  systemctl daemon-reload
  if [[ $mode == stop ]]; then
    [[ $phase == quiescing && $status == Running ]]
    "$runner" abandon-capture hostlab-app "$(jq -r .recovery_point "$journal")"
  else
    [[ $phase == snapshotted && $status == Stopped ]]
    systemctl start backup-guests.service
    [[ $(jq -r .phase "$journal") == cleaned ]]
  fi
  [[ $(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-app") | .status') == Running ]]
  printf 'Incus %s API failure preserved recoverable state\n' "$mode"
done
