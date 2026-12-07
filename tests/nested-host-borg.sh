#!/usr/bin/env bash
set -euo pipefail
umask 077

if [[ ! -f /etc/incus-backup-synthetic-host-lab ]]; then
  echo "requires a marked disposable nested host" >&2
  exit 2
fi
if [[ $# -ne 5 || ! -x $1 || ! $2 =~ ^incus-backup-hostlab-[a-z0-9-]+$ || ! -d $3 || ! $4 =~ ^hostlab-[a-z0-9-]+$ || ! $5 =~ ^(container|virtual-machine)$ ]]; then
  echo "usage: $0 ARCHIVE_HOSTLAB_BINARY RECOVERY_POINT JOURNAL_ROOT INSTANCE KIND" >&2
  exit 2
fi
archive_binary=$1
name=$4 kind=$5
point=$2
stage="/run/incus-backup/prod/$name"
repository=/var/tmp/incus-backup-rust-borg
restore="/var/tmp/incus-backup-rust-restore-$point"
journal_root=$3
archive="hostlab--prod--${name}--${point}"
recovered="hostlab-recovered-$$"
recovered_instance_created=false
declare -a recovered_volumes=()
export BORG_PASSPHRASE=synthetic-only-hostlab-passphrase
export BORG_BASE_DIR=/var/tmp/incus-backup-synthetic-borg-state

unmount_stage() {
  if mountpoint -q "$stage/volumes/persist-data"; then umount "$stage/volumes/persist-data"; fi
  if mountpoint -q "$stage/volumes/persist"; then umount "$stage/volumes/persist"; fi
}
cleanup() {
  unmount_stage
  if [[ $recovered_instance_created == true ]]; then
    incus delete "$recovered" --force --project prod || true
  fi
  local volume
  for volume in "${recovered_volumes[@]}"; do
    incus storage volume delete fast "$volume" --project prod || true
  done
}
trap cleanup EXIT

mkdir -p "$stage/volumes/persist" "$stage/volumes/persist-data"
chmod 700 "$stage"
primary_dataset='' secondary_dataset='' primary_guid='' secondary_guid=''
for role in persist persist-data; do
  pool=fast
  if [[ $role == persist-data ]]; then pool=bulk; fi
  source=$(findmnt -n -o SOURCE --mountpoint "/var/lib/incus/storage-pools/$pool/custom/prod_${name}-$role")
  [[ -n $source ]]
  snapshot="${source}@snapshot-${point}"
  zfs list -H -t snapshot "$snapshot" >/dev/null
  guid=$(zfs get -H -o value guid "$snapshot")
  if [[ $role == persist ]]; then
    primary_dataset=$source primary_guid=$guid
  else
    secondary_dataset=$source secondary_guid=$guid
  fi
  mount -t zfs -o ro "$snapshot" "$stage/volumes/$role"
  findmnt -n -o OPTIONS --mountpoint "$stage/volumes/$role" | grep -Eq '(^|,)ro(,|$)'
  [[ $(cat "$stage/volumes/$role/marker") == before || $(cat "$stage/volumes/$role/marker") == secondary-before ]]
done

cat > "$stage/manifest.json" <<EOF
{
  "schema_version": 1,
  "host": "hostlab",
  "project": "prod",
  "instance": "$name",
  "instance_type": "$kind",
  "recovery_point": "$point",
  "original_status": "Running",
  "consistency": "clean-shutdown",
  "root_included": false,
  "volumes": [
    {"pool":"fast","source":"${name}-persist","mount":"/persist","dataset":"$primary_dataset","snapshot":"$point","snapshot_guid":"$primary_guid","archive_path":"volumes/persist"},
    {"pool":"bulk","source":"${name}-persist-data","mount":"/persist-data","dataset":"$secondary_dataset","snapshot":"$point","snapshot_guid":"$secondary_guid","archive_path":"volumes/persist-data"}
  ]
}
EOF
mkdir -p "$stage/config"
incus config show "$name" --project prod > "$stage/config/instance.yaml"
incus config show "$name" --expanded --project prod > "$stage/config/expanded.yaml"
incus query "/1.0/storage-pools/fast/volumes/custom/${name}-persist?project=prod" > "$stage/config/volumes.json"

if [[ ! -d $repository ]]; then borg init --encryption=repokey "$repository" >/dev/null; fi
"$archive_binary" "$journal_root" "$stage" "$repository" "$name"
borg list --json-lines "${repository}::${archive}" | grep -q '"path": "volumes/persist/marker"'
borg list --json-lines "${repository}::${archive}" | grep -q '"path": "volumes/persist-data/marker"'
mkdir -p "$restore"
(
  cd "$restore"
  borg extract "${repository}::${archive}"
)
[[ $(cat "$restore/volumes/persist/marker") == before ]]
[[ $(cat "$restore/volumes/persist-data/marker") == secondary-before ]]
[[ ! -e $restore/root-sentinel ]]
vm_flags=()
memory=512MiB
if [[ $kind == virtual-machine ]]; then
  vm_flags=(--vm -d "root,size=6GiB")
  memory=768MiB
  unmount_stage
  incus stop "$name" --project prod
  incus delete "$name" --project prod
  incus storage volume delete fast "${name}-persist" --project prod
  incus storage volume delete bulk "${name}-persist-data" --project prod
fi
incus storage volume create fast "${recovered}-persist" size=512MiB --project prod
recovered_volumes+=("${recovered}-persist")
incus storage volume create fast "${recovered}-persist-data" size=512MiB --project prod
recovered_volumes+=("${recovered}-persist-data")
incus init images:debian/13 "$recovered" "${vm_flags[@]}" --project prod -c limits.cpu=1 -c limits.memory="$memory" -q
recovered_instance_created=true
device_flags=()
if [[ $kind == virtual-machine ]]; then device_flags=(io.bus=virtiofs); fi
incus config device add "$recovered" persist disk pool=fast source="${recovered}-persist" path=/persist "${device_flags[@]}" --project prod
incus config device add "$recovered" persist-data disk pool=fast source="${recovered}-persist-data" path=/persist-data "${device_flags[@]}" --project prod
incus start "$recovered" --project prod
findmnt --mountpoint "/var/lib/incus/storage-pools/fast/custom/prod_${recovered}-persist" >/dev/null
findmnt --mountpoint "/var/lib/incus/storage-pools/fast/custom/prod_${recovered}-persist-data" >/dev/null
cp -a "$restore/volumes/persist/." "/var/lib/incus/storage-pools/fast/custom/prod_${recovered}-persist/"
cp -a "$restore/volumes/persist-data/." "/var/lib/incus/storage-pools/fast/custom/prod_${recovered}-persist-data/"
for attempt in {1..30}; do
  if incus exec "$recovered" --project prod -- true >/dev/null 2>&1; then break; fi
  sleep 2
done
echo "recovered guest agent checked after $attempt attempts"
[[ $(incus exec "$recovered" --project prod -- cat /persist/marker) == before ]]
[[ $(incus exec "$recovered" --project prod -- cat /persist-data/marker) == secondary-before ]]
echo "nested host: encrypted Borg archive restored into fresh Incus volumes and guest; secondary moved from bulk to fast"
