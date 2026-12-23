#!/usr/bin/env bash
# On the disposable backup lab only. Exercise real Incus accounting and
# preseed updates without touching either of the guest fixture projects.
set -euo pipefail
[[ -e /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
project="clone-quota-$RANDOM"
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
incus project set "$project" limits.disk.pool.fast=20GiB
volume copy fast/original/cut fast/candidate
state '.resources["disk.fast"].usage == 17179869184'
origin=$(zfs get -Hp -o value origin "fast/custom/${project}_candidate")
[[ $origin == "fast/custom/${project}_original@snapshot-cut" ]]
printf 'projects:\n- name: %s\n  config:\n    limits.disk.pool.fast: ""\n' "$project" |
  incus admin init --preseed
state '.resources.memory.limit == 1073741824 and .resources["disk.fast"] == null'
volume delete fast candidate
volume delete fast original
incus project delete "$project"
