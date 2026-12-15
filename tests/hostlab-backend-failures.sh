#!/usr/bin/env bash
# Exercise the production CLI adapter with controlled subprocess failures.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 1 ]]
runner=$1
work=/run/hostlab-incus-failure
dropin=/run/systemd/system/backup-guests.service.d/backend-test.conf
[[ ! -e $work && ! -e $dropin ]]
mkdir -m 700 "$work"
real_incus=$(command -v incus)
cleanup() {
  rm -f "$dropin"
  systemctl daemon-reload
  rm -rf "$work"
}
trap cleanup EXIT
for mode in stop start; do
  printf '#!%s\n' "$(command -v bash)" >"$work/incus"
  cat >>"$work/incus" <<EOF_WRAPPER
set -euo pipefail
if [[ \${1:-} == --force-local && \${2:-} == '$mode' && \${3:-} == hostlab-app ]]; then
  echo 'injected Incus $mode failure' >&2
  exit 1
fi
exec '$real_incus' "\$@"
EOF_WRAPPER
  chmod 700 "$work/incus"
  mkdir -p "$(dirname "$dropin")"
  printf '[Service]\nEnvironment=PATH=%s:/run/current-system/sw/bin:/run/current-system/sw/sbin\n' "$work" >"$dropin"
  systemctl daemon-reload
  if systemctl start backup-guests.service; then echo 'injected backend error was hidden' >&2; exit 1; fi
  # shellcheck disable=SC2016 # Expanded in the child shell.
  journal=$(find /var/lib/incus-backup/journals -path '*/prod-hostlab-app-*/state.json' -exec sh -c 'phase=$(jq -r .phase "$1"); case "$phase" in quiescing|snapshotted) printf "%s\n" "$1" ;; esac' sh {} \;)
  [[ -n $journal && $(printf '%s\n' "$journal" | wc -l) == 1 ]]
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
  printf 'Incus %s subprocess failure preserved recoverable state\n' "$mode"
done
