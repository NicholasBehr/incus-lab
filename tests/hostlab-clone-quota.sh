#!/usr/bin/env bash
# On the disposable backup lab only. Prove an in-place restore fits a
# project where explicit volume copies fail and newer snapshots are safe.
set -euo pipefail
[[ -e /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
project="restore-quota-$RANDOM"
volume() { incus --force-local --project "$project" storage volume "$@"; }
state() { incus query "/1.0/projects/$project/state" | jq -e "$1" >/dev/null; }
incus project create "$project" -c limits.disk.pool.fast=12GiB -c limits.memory=1GiB
volume create fast original size=8GiB zfs.block_mode=false
volume snapshot create fast original cut
state '.resources["disk.fast"].usage == 8589934592'
if volume copy fast/original/cut fast/candidate; then
  echo 'Expected a project quota rejection' >&2
  exit 1
fi
volume snapshot create fast original newer
if volume snapshot restore fast original cut; then
  echo 'Unsafe rollback past a newer snapshot' >&2
  exit 1
fi
volume snapshot delete fast original newer
volume snapshot restore fast original cut
state '.resources["disk.fast"].usage == 8589934592'
volume delete fast original
incus project delete "$project"
