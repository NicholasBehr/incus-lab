#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab ]]
[[ $(hostname -s) == backup-guests-lab ]]
veth=$(incus config get borg-server volatile.eth0.host_name --project test)
[[ $veth =~ ^veth[a-z0-9]+$ ]]
# Only the synthetic Borg server's dedicated interface is rate limited.
modprobe sch_tbf
tc qdisc add dev "$veth" root tbf rate 4mbit burst 64kb latency 500ms
cleanup() {
  tc qdisc del dev "$veth" root
}
trap cleanup EXIT
# Uncompressible data makes an actual in-flight upload observable.
incus exec hostlab-app --project prod -- sh -ec 'test ! -e /persist-data/upload-test; dd if=/dev/urandom of=/persist-data/upload-test bs=1M count=16 status=none; sync'
systemctl start --no-block backup-guests.service
for _ in {1..600}; do
  invocation=$(systemctl show backup-guests.service -p InvocationID --value)
  if [[ -n $invocation ]] && journalctl "_SYSTEMD_INVOCATION_ID=$invocation" -o cat --no-pager | grep -Fx 'backup-guests: uploading persistence archive'; then
    break
  fi
  sleep 0.1
done
[[ -n $invocation ]]
journalctl "_SYSTEMD_INVOCATION_ID=$invocation" -o cat --no-pager | grep -Fx 'backup-guests: uploading persistence archive'
# Wait for the next guest to resume before killing the whole service cgroup.
for _ in {1..100}; do
  if journalctl "_SYSTEMD_INVOCATION_ID=$invocation" -o cat --no-pager | grep -F 'capturing and resuming prod/hostlab-db completed'; then
    break
  fi
  sleep 0.1
done
journalctl "_SYSTEMD_INVOCATION_ID=$invocation" -o cat --no-pager | grep -F 'capturing and resuming prod/hostlab-db completed'
sleep 1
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
trap - EXIT
systemctl reset-failed backup-guests.service
systemctl start backup-guests.service
[[ $(jq -r .phase "$journal") == cleaned && $(jq -r .recovery_point "$journal") == "$point" ]]
incus exec hostlab-app --project prod -- rm /persist-data/upload-test
printf 'killed in-flight upload replayed the same recovery point and cleaned snapshots; service stayed running\n'
