#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 6 ]]; then
  echo "usage: check-service-mount PROJECT SERVICE ROLE PATH VOLUME TYPE" >&2
  exit 2
fi

project=$1 service=$2 role=$3 mount_path=$4 volume=$5 instance_type=$6
case "$project" in prod|test) ;; *) echo "invalid project" >&2; exit 2 ;; esac
case "$role:$mount_path" in persist:/persist|persist-data:/persist-data) ;; *) echo "invalid mount role/path" >&2; exit 2 ;; esac
case "$instance_type" in container|virtual-machine) ;; *) echo "invalid instance type" >&2; exit 2 ;; esac
if [[ "$volume" != "$service-$role" ]]; then
  echo "unexpected volume name: $volume" >&2
  exit 2
fi

if [[ -L "$mount_path" ]] || ! mountpoint -q -- "$mount_path"; then
  echo "$mount_path is not an independent mount point" >&2
  exit 1
fi
fstype=$(findmnt -rn -M "$mount_path" -o FSTYPE)
if [[ -z "$fstype" ]] || { [[ "$instance_type" == virtual-machine ]] && [[ "$fstype" != virtiofs ]]; }; then
  echo "$mount_path has unexpected filesystem type: $fstype" >&2
  exit 1
fi

marker="$mount_path/.incus-service-volume"
expected="$project:$service:$role:$volume"
if [[ ! -f "$marker" ]] || [[ -L "$marker" ]] || [[ $(cat -- "$marker") != "$expected" ]]; then
  echo "$mount_path lacks the expected service volume marker" >&2
  exit 1
fi
