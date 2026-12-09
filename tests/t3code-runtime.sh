#!/usr/bin/env bash
# Run synchronously under incus-backup with-lock on the disposable nested host.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 1 && $1 =~ ^[0-9a-f]{64}$ ]]
image=$1
names=(t3-identity-a t3-identity-b)
created=()
for name in "${names[@]}"; do
  if incus --force-local info "$name" --project test >/dev/null 2>&1; then exit 1; fi
  if incus --force-local storage volume show fast "$name-persist" --project test >/dev/null 2>&1; then exit 1; fi
done
cleanup() {
  for name in "${created[@]}"; do
    incus --force-local delete "$name" --force --project test || true
    incus --force-local storage volume delete fast "$name-persist" --project test || true
  done
}
trap cleanup EXIT
guest() { local name=$1; shift; incus --force-local exec "$name" --project test -- /run/current-system/sw/bin/bash -lc "$*"; }
ready() {
  local name=$1
  for _ in {1..90}; do
    if guest "$name" 'systemctl is-active --quiet t3code && curl -fsS -o /dev/null http://127.0.0.1:3773/'; then return; fi
    sleep 1
  done
  return 1
}
for name in "${names[@]}"; do
  incus --force-local init "$image" "$name" --project test -c limits.cpu=1 -c limits.memory=1GiB -c security.nesting=true -c security.guestapi=true -d root,size=6GiB
  created+=("$name")
  incus --force-local storage volume create fast "$name-persist" --project test size=512MiB zfs.block_mode=false
  incus --force-local config device add "$name" persist disk pool=fast source="$name-persist" path=/persist --project test
  incus --force-local start "$name" --project test
  # Metadata and startup must fail closed, even before any volume is initialized.
  for _ in {1..30}; do guest "$name" 'test -f /etc/service-enrollment.json' && break; sleep 1; done
  if guest "$name" 'service-enroll identity'; then exit 1; fi
  incus --force-local config set "$name" user.service.project=default --project test
  if guest "$name" 'service-enroll identity'; then exit 1; fi
  incus --force-local config set "$name" user.service.project=test --project test
  guest "$name" 'service-enroll identity' | jq -e --arg name "$name" '.name == $name and .project == "test"' >/dev/null
  guest "$name" 'mountpoint -q /persist && echo test:wrong:persist:wrong-persist > /persist/.incus-service-volume'
  if guest "$name" 'service-enroll prepare'; then exit 1; fi
  guest "$name" "printf '%s\n' test:$name:persist:$name-persist > /persist/.incus-service-volume"
  incus --force-local restart "$name" --project test --timeout 120
  ready "$name"
  [[ $(guest "$name" hostname) == "$name" ]]
  guest "$name" "echo $name > /var/lib/t3code/projects/identity-sentinel; touch /root/root-sentinel"
done
for name in "${names[@]}"; do
  incus --force-local stop "$name" --project test --timeout 120
  incus --force-local storage volume snapshot create fast "$name-persist" pre-identity-rebuild --project test
  incus --force-local rebuild "$image" "$name" --project test
  incus --force-local start "$name" --project test
  ready "$name"
  [[ $(guest "$name" hostname) == "$name" ]]
  [[ $(guest "$name" 'cat /var/lib/t3code/projects/identity-sentinel') == "$name" ]]
  guest "$name" 'test ! -e /root/root-sentinel'
  incus --force-local storage volume snapshot delete fast "$name-persist" pre-identity-rebuild --project test
  printf '%s: same image, distinct identity and volume, root rotation passed\n' "$name"
done
