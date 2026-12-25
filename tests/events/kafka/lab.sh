#!/usr/bin/env bash
# In a fresh disposable backup-lab VM only. Exercise the real release image
# on loopback, with no Tailscale login, provider access or production secrets.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ -s kafka-meta.tar.xz && -s kafka-root.tar.xz ]]
scripts=$(dirname "$(realpath "$0")")
umask 077
i() { incus --project test "$@" </dev/null; }
guest() { i exec kafka-test -- /run/current-system/sw/bin/bash -lec "$1"; }
ready() {
  local state
  for _ in {1..60}; do
    state=$(guest "systemctl is-system-running --wait" || true)
    if [[ $state == running || $state == degraded ]]; then return 0; fi
    sleep 1
  done
  return 1
}
[[ $(i list -f json | jq length) == 0 ]]
i image import kafka-meta.tar.xz kafka-root.tar.xz --alias kafka
i storage volume create fast kafka-test-persist size=1GiB
i init kafka kafka-test --no-profiles --storage fast -c user.service.kind=kafka -d root,size=8GiB -c limits.memory=2GiB -c limits.cpu=1 -c user.service.project=test
i config device add kafka-test persist disk pool=fast source=kafka-test-persist path=/persist
i start kafka-test
ready
guest 'guest-state prepare --initialize'
i restart kafka-test --timeout 120
ready
guest 'systemctl start kafka-topics; kafka-health; install -d -m700 /run/test-client'
# Keep the Python negative-test client in the disposable lab host.
# Only enter the test container's loopback network namespace.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 -c "import secrets; print(secrets.token_hex(32))" >"$work/password"
i file push "$work/password" kafka-test/run/test-client/password
guest 'kafka-enroll apply incus-lab-a --loopback </run/test-client/password'
pid=$(i list kafka-test --format=json | jq -er '.[] | select(.name=="kafka-test") | .state.pid | select(. > 1)')
nsenter --net --target "$pid" python3 "$scripts/negative.py" <"$work/password"
guest 'systemctl restart kafka; systemctl start kafka-topics; kafka-health; guest-state status'
guest 'kafka-enroll probe incus-lab-a </run/test-client/password; kafka-enroll revoke incus-lab-a; ! kafka-enroll probe incus-lab-a </run/test-client/password'
