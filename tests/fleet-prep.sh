#!/usr/bin/env bash
# Only on a disposable nested Incus host built from fleet-host.nix.
set -euo pipefail
[[ -e /etc/incus-backup-synthetic-host-lab ]]
case "$(hostname -s):$(cat /etc/fleet-generation)" in
  backup-guests-lab:east|fleet-west:west) ;;
  *) exit 1 ;;
esac
systemctl start incus-preseed fleet-fixture
[[ $(incus list --project prod -f json | jq length) == 0 ]]
# Supply an isolated health-check sentinel on the fixture's loop pool.
if ! zfs list fast/host/root@blank >/dev/null 2>&1; then
  backup-guests with-lock -- bash -ec 'zfs create -p -o mountpoint=none fast/host/root; zfs snapshot fast/host/root@blank'
fi
deploy host generations
deploy host doctor
