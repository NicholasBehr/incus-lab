#!/usr/bin/env bash
set -euo pipefail
umask 077
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 3 ]]
kind=$1 image=$2 probe=$3
[[ $kind == container || $kind == virtual-machine ]]
name="hostlab-restore-${kind}"
# The VM's exact persistence device paths are opted into exclusive mmap in
# tests/backup-lab-host.nix. Refuse to adopt or delete an existing fixture.
if incus info "$name" --project prod >/dev/null 2>&1; then exit 1; fi
for pool in fast bulk; do
  for role in persist persist-data external; do
    if incus storage volume show "$pool" "$name-$role" --project prod >/dev/null 2>&1; then exit 1; fi
  done
done
work=$(mktemp -d)
export BORG_REPO=ssh://borg@10.78.0.3/./repo
export BORG_PASSCOMMAND='cat /root/borg-passphrase'
export BORG_RSH='ssh -i /root/borg-backup-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts'
export BORG_BASE_DIR=/var/cache/incus-backup/borg
vm_args=() disk_args=()
if [[ $kind == virtual-machine ]]; then vm_args=(--vm -c security.secureboot=false); disk_args=(io.bus=virtiofs); fi
secondary_pool=bulk
cleanup() {
  if [[ ${KEEP_FAILED_FIXTURE:-0} == 1 && $? != 0 ]]; then
    printf "preserved failed fixture %s and workdir %s\n" "$name" "$work" >&2
    return
  fi
  incus delete "$name" --force --project prod 2>/dev/null || true
  for pool in fast bulk; do
    for role in persist persist-data external; do
      incus storage volume delete "$pool" "$name-$role" --project prod 2>/dev/null || true
    done
  done
  rm -rf "$work"
}
trap cleanup EXIT
wait_for_agent() {
  for _ in {1..120}; do
    if incus exec "$name" --project prod -- true 2>/dev/null; then return 0; fi
    sleep 1
  done
  echo "$name agent did not become ready" >&2
  return 1
}
provision() {
  incus init "$image" "$name" --project prod "${vm_args[@]}" -c limits.cpu=1 -c limits.memory="${HOSTLAB_GUEST_MEMORY:-1GiB}" -c user.service.revision=hostlab-fixture-v1 -d root,size=4GiB
  for role in persist persist-data external; do
    pool=fast path=/persist
    if [[ $role == persist-data ]]; then pool=$secondary_pool path=/persist-data; fi
    if [[ $role == external ]]; then path=/data; fi
    incus storage volume create "$pool" "$name-$role" --project prod size=512MiB
    incus config device add "$name" "$role" disk pool="$pool" source="$name-$role" path="$path" "${disk_args[@]}" --project prod
  done
  incus start "$name" --project prod
  wait_for_agent
  incus exec "$name" --project prod -- sh -ec 'rm -f /etc/resolv.conf; printf "nameserver 1.1.1.1\n" >/etc/resolv.conf; apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 sqlite3 acl'
  incus file push "$probe" "$name/root/probe.py" --project prod
  if [[ $kind == virtual-machine ]]; then
    # shellcheck disable=SC2016 # Expanded by the guest/child shell.
    incus exec "$name" --project prod -- sh -ec 'test "$(findmnt -n -o FSTYPE --mountpoint /persist)" = virtiofs; test "$(findmnt -n -o FSTYPE --mountpoint /persist-data)" = virtiofs'
  fi
}
provision
incus exec "$name" --project prod -- python3 /root/probe.py seed
incus exec "$name" --project prod -- setfacl -m u:1235:r /persist/metadata
incus exec "$name" --project prod -- getfacl -n /persist/metadata >"$work/acl"
revision=hostlab-fixture-v1
if [[ -n ${HOSTLAB_INSTANCE_RUNNER:-} ]]; then
  env -u BORG_REPO -u BORG_RSH -u BORG_BASE_DIR -u BORG_PASSCOMMAND \
    python3 tests/hostlab-instances.py "$HOSTLAB_INSTANCE_RUNNER" fixture "$name" "$image"
  revision=$(incus config get "$name" user.service.revision --project prod)
  id=$(jq -r --arg name "$name" 'select(.name==$name and .retired==false)|.id' /var/lib/incus-backup/instances/*.json)
  [[ $id =~ ^[0-9a-f]{32}$ ]]
  dir="/var/lib/incus-backup-credentials/$id"
  export BORG_REPO="ssh://borg@10.78.0.3:23/./borg/$name-${id:0:12}"
  export BORG_PASSCOMMAND="cat $dir/passphrase"
  export BORG_RSH="ssh -F /dev/null -i $dir/ssh-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=$dir/known-hosts"
  export BORG_BASE_DIR="$work/borg"
else
  systemctl start backup-guests.service
fi
journal=$(find /var/lib/incus-backup/journals -path "*/prod-$name-*/state.json" | sort | tail -1)
[[ -n $journal && $(jq -r .phase "$journal") == cleaned ]]
point=$(jq -r .recovery_point "$journal")
archive="$(hostname -s)--prod--$name--$point"
borg list --json-lines "$BORG_REPO::$archive" >"$work/items"
jq -s -e 'all(.[]; (.path | startswith("volumes/persist/") or startswith("volumes/persist-data/") or startswith("config/") or . == "manifest.json" or . == "config" or . == "volumes/persist" or . == "volumes/persist-data"))' "$work/items" >/dev/null
jq -s -e 'all(.[]; (.path | contains("excluded-sentinel") | not))' "$work/items" >/dev/null
mkdir "$work/extracted"
(cd "$work/extracted"; borg extract --sparse "$BORG_REPO::$archive")
jq -e --arg image "$image" --arg revision "$revision" '.recovery_metadata |
  .capture_timestamp_unix > 0 and
  .configuration_revision == $revision and
  (.root_image | startswith($image)) and
  (.persistence_devices | keys) == ["persist", "persist-data"] and
  .external_dependencies.external.path == "/data" and
  (.volume_properties | length) == 2' "$work/extracted/manifest.json" >/dev/null
# Backup resumes the VM before its agent is necessarily ready.
wait_for_agent
# An incompatible schema mutation after capture must not appear in recovery.
incus exec "$name" --project prod -- sqlite3 /persist-data/records.sqlite 'ALTER TABLE records RENAME COLUMN value TO migrated_value; DELETE FROM records WHERE id=999;'
incus delete "$name" --force --project prod
incus storage volume delete fast "$name-persist" --project prod
incus storage volume delete bulk "$name-persist-data" --project prod
incus storage volume delete fast "$name-external" --project prod
secondary_pool=fast
provision
incus stop "$name" --project prod --timeout 90
for role in persist persist-data; do
  target="/var/lib/incus/storage-pools/fast/custom/prod_$name-$role"
  dataset="fast/custom/prod_$name-$role"
  if ! findmnt --mountpoint "$target" >/dev/null; then mount -t zfs "$dataset" "$target"; fi
  [[ $(findmnt -n -o SOURCE --mountpoint "$target") == "fast/custom/prod_$name-$role" ]]
  cp -a "$work/extracted/volumes/$role/." "$target/"
  umount "$target"
done
incus start "$name" --project prod
wait_for_agent
incus exec "$name" --project prod -- python3 /root/probe.py verify
incus exec "$name" --project prod -- getfacl -n /persist/metadata >"$work/restored-acl"
cmp "$work/acl" "$work/restored-acl"
incus exec "$name" --project prod -- sh -ec 'test ! -e /data/excluded-sentinel; test ! -e /root/root-excluded-sentinel; test ! -e /persist/external-link; test -L /persist/external-link'
printf '%s full recovery and incompatible schema rollback passed; bulk relocated to fast\n' "$kind"
