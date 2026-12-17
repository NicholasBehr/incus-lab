#!/usr/bin/env bash
# Invoke through backup-guests with-lock inside a fresh disposable host lab.
set -euo pipefail
test -e /etc/incus-backup-synthetic-host-lab
test "$(hostname -s)" = backup-guests-lab
[[ $# == 1 && $1 =~ ^[a-f0-9]{64}$ ]]
for index in {1..9}; do
  name="lab-scale-$index"
  incus init "$1" "$name" --project prod -c limits.cpu=1 -c limits.memory=128MiB -d root,size=2GiB
  incus storage volume create fast "$name-persist" --project prod size=96MiB
  incus config device add "$name" persist disk pool=fast source="$name-persist" path=/persist --project prod
  incus start "$name" --project prod
  incus exec "$name" --project prod -- sh -ec 'dd if=/dev/urandom of=/persist/probe bs=1M count=1 status=none; sync'
  if (( index > 3 )); then incus stop "$name" --timeout 90 --project prod; fi
done
