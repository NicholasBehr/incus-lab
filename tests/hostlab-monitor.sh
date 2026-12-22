#!/usr/bin/env bash
# Exercise systemd success/failure routing with no external notifications.
set -euo pipefail
test -e /etc/incus-backup-synthetic-host-lab
test "$(hostname -s)" = backup-guests-lab
cfg=/etc/backup-guests-instances.json
test "$(jq -r .enrollment.trust.storage "$cfg")" = box@127.0.0.1
unitdir=/run/systemd/system
tmp=$(mktemp -d)
trap 'rm -f "$unitdir"/hostlab-backup-{health,success,failure}.service; systemctl daemon-reload; rm -rf "$tmp"' EXIT
for state in failure success; do
  cat > "$unitdir/hostlab-backup-$state.service" <<UNIT
[Service]
Type=oneshot
ExecStart=$(command -v touch) $tmp/$state
UNIT
done
write_check() {
  cat > "$unitdir/hostlab-backup-health.service" <<UNIT
[Unit]
OnFailure=hostlab-backup-failure.service
OnSuccess=hostlab-backup-success.service
[Service]
Type=oneshot
ExecStart=$(command -v backup-guests) health --json
$1
UNIT
  systemctl daemon-reload
}
await_event() {
  for _ in {1..50}; do
    if test -f "$tmp/$1"; then return; fi
    sleep 0.1
  done
  echo "Missing $1 hook" >&2
  exit 1
}
write_check ""
systemctl start hostlab-backup-health
await_event success
test ! -e "$tmp/failure"
rm "$tmp/success"
# Force every capture older than one minute to miss the test window.
jq --arg clock "$(TZ=Europe/Zurich date -d '1 minute ago' +%H:%M)" \
  '.windows.night=$clock | .grace_seconds=0' "$cfg" > "$tmp/overdue"
write_check "BindReadOnlyPaths=$tmp/overdue:$cfg"
if systemctl start hostlab-backup-health 2>/dev/null; then exit 1; fi
await_event failure
test ! -e "$tmp/success"
journalctl -u hostlab-backup-health -b --no-pager -o cat | grep -F '"protection":"overdue"' >/dev/null
systemctl reset-failed hostlab-backup-health
backup-guests health --json | jq -e .healthy >/dev/null
echo "Healthy heartbeat and overdue alert delivered to local units. Real schedule unchanged."
