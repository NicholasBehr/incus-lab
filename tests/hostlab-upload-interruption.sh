#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab ]]
work=/run/hostlab-borg-interruption
dropin=/run/systemd/system/backup-guests.service.d/upload-test.conf
[[ ! -e $work && ! -e $dropin ]]
mkdir -m 700 "$work"
real_borg=$(command -v borg)
cleanup() {
  rm -f "$dropin"
  systemctl daemon-reload
  rm -rf "$work"
}
trap cleanup EXIT
# Uncompressible data makes an actual in-flight upload observable.
incus exec hostlab-app --project prod -- sh -ec 'test ! -e /persist-data/upload-test; dd if=/dev/urandom of=/persist-data/upload-test bs=1M count=16 status=none; sync'
printf '#!%s\n' "$(command -v bash)" >"$work/borg"
cat >>"$work/borg" <<EOF_WRAPPER
set -euo pipefail
if [[ \$1 == create ]]; then
  touch '$work/upload-started'
  exec '$real_borg' "\$@" --upload-ratelimit 256
fi
exec '$real_borg' "\$@"
EOF_WRAPPER
chmod 700 "$work/borg"
mkdir -p "$(dirname "$dropin")"
printf '[Service]\nEnvironment=PATH=%s:/run/current-system/sw/bin:/run/current-system/sw/sbin\n' "$work" >"$dropin"
systemctl daemon-reload
systemctl start --no-block backup-guests.service
for _ in {1..600}; do
  [[ -e $work/upload-started ]] && break
  sleep 0.1
done
[[ -e $work/upload-started ]]
sleep 2
journal=$(find /var/lib/incus-backup/journals -path '*/prod-hostlab-app-*/state.json' | sort | tail -1)
# Select by active phase, because named fault-test points do not sort by date.
# shellcheck disable=SC2016 # Expanded by the guest/child shell.
journal=$(find /var/lib/incus-backup/journals -path '*/prod-hostlab-app-*/state.json' -exec sh -c 'test "$(jq -r .phase "$1")" = resumed && printf "%s\n" "$1"' sh {} \;)
[[ -n $journal && $(printf '%s\n' "$journal" | wc -l) == 1 ]]
point=$(jq -r .recovery_point "$journal")
systemctl kill --kill-whom=all --signal=SIGKILL backup-guests.service
for _ in {1..100}; do
  [[ $(systemctl show backup-guests.service -p ActiveState --value) != deactivating ]] && break
  sleep 0.1
done
[[ $(jq -r .phase "$journal") == resumed ]]
[[ $(incus list --project prod --format json | jq -r '.[] | select(.name == "hostlab-app") | .status') == Running ]]
cleanup
systemctl reset-failed backup-guests.service
systemctl start backup-guests.service
[[ $(jq -r .phase "$journal") == cleaned && $(jq -r .recovery_point "$journal") == "$point" ]]
incus exec hostlab-app --project prod -- rm /persist-data/upload-test
printf 'killed in-flight upload replayed the same recovery point and cleaned snapshots; service stayed running\n'
