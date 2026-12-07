#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 4 ]] || [[ ! $1 =~ ^[a-z][a-z0-9-]*$ ]] ||
  [[ ! $2 =~ ^[0-9a-f]{64}$ ]] || [[ ! $3 =~ ^[0-9a-f]{64}$ ]] || [[ ! -x $4 ]]; then
  echo "usage: $0 REMOTE CONTAINER_IMAGE VM_IMAGE CAPTURE_TEST_BINARY" >&2
  exit 2
fi
remote=$1 container_image=$2 vm_image=$3 capture=$4
incus query "${remote}:/1.0/projects/test" | jq -e '.config.restricted == "true"' >/dev/null

declare -a instances=() volumes=()
journals=$(mktemp -d)
cleanup() {
  local name item pool volume
  for name in "${instances[@]}"; do
    incus delete "${remote}:${name}" --force --project test || true
  done
  for item in "${volumes[@]}"; do
    pool=${item%%:*}
    volume=${item#*:}
    incus storage volume delete "${remote}:${pool}" "$volume" --project test || true
  done
  rm -rf "$journals"
}
trap cleanup EXIT

wait_for_agent() {
  local name=$1 attempt
  for attempt in {1..30}; do
    if incus exec "${remote}:${name}" --project test -- true >/dev/null 2>&1; then
      return 0
    fi
    sleep 2
  done
  echo "guest agent did not become ready after $attempt attempts: $name" >&2
  return 1
}

run_fixture() {
  local kind=$1 image=$2 secondary_pool=$3 name=$4
  local primary="${name}-persist" secondary="${name}-persist-data" recovery
  recovery="incus-backup-live-$(date +%s)-$$"
  local -a vm_flag=()
  if [[ $kind == virtual-machine ]]; then vm_flag=(--vm); fi

  incus storage volume create "${remote}:fast" "$primary" size=1GiB --project test
  volumes+=("fast:$primary")
  incus storage volume create "${remote}:${secondary_pool}" "$secondary" size=1GiB --project test
  volumes+=("${secondary_pool}:$secondary")
  incus init "${remote}:${image}" "${remote}:${name}" "${vm_flag[@]}" \
    -c limits.cpu=1 -c limits.memory=768MiB --project test
  instances+=("$name")
  if [[ $kind == virtual-machine ]]; then
    incus config device add "${remote}:${name}" persist disk pool=fast source="$primary" path=/persist io.bus=virtiofs --project test
    incus config device add "${remote}:${name}" persist-data disk pool="$secondary_pool" source="$secondary" path=/persist-data io.bus=virtiofs --project test
  else
    incus config device add "${remote}:${name}" persist disk pool=fast source="$primary" path=/persist --project test
    incus config device add "${remote}:${name}" persist-data disk pool="$secondary_pool" source="$secondary" path=/persist-data --project test
  fi
  incus start "${remote}:${name}" --project test
  wait_for_agent "$name"
  incus exec "${remote}:${name}" --project test -- sh -ec \
    "printf '%s\\n' before > /persist/live-marker; printf '%s\\n' before > /persist-data/live-marker"

  "$capture" "$remote" "$name" "$secondary_pool" "$journals/$name" "$recovery" > "$journals/$name-result.json"
  jq -e '.phase == "resumed" and (.snapshots | length == 2)' "$journals/$name-result.json" >/dev/null
  incus query "${remote}:/1.0/instances/${name}?project=test" | jq -e '.status == "Running"' >/dev/null
  wait_for_agent "$name"
  incus storage volume snapshot list "${remote}:fast" "$primary" --format=json --project test | jq -e --arg expected "$primary/$recovery" 'any(.[]; .name == $expected)' >/dev/null
  incus storage volume snapshot list "${remote}:${secondary_pool}" "$secondary" --format=json --project test | jq -e --arg expected "$secondary/$recovery" 'any(.[]; .name == $expected)' >/dev/null
  incus exec "${remote}:${name}" --project test -- sh -ec \
    "printf '%s\\n' after > /persist/live-marker; printf '%s\\n' after > /persist-data/live-marker"
  local primary_restore="${primary}-restore" secondary_restore="${secondary}-restore"
  incus storage volume copy "${remote}:fast/${primary}/${recovery}" "${remote}:fast/${primary_restore}" --project test
  volumes+=("fast:$primary_restore")
  incus storage volume copy "${remote}:${secondary_pool}/${secondary}/${recovery}" "${remote}:fast/${secondary_restore}" --project test
  volumes+=("fast:$secondary_restore")
  [[ $(incus storage volume file pull "${remote}:fast" "$primary_restore/live-marker" - --project test) == before ]]
  [[ $(incus storage volume file pull "${remote}:fast" "$secondary_restore/live-marker" - --project test) == before ]]
  echo "$kind: both snapshots captured while stopped; instance resumed; snapshot copies retained pre-restart data"
}

suffix="$(date +%s)-$$"
run_fixture container "$container_image" fast "codex-cap-c-$suffix"
run_fixture virtual-machine "$vm_image" bulk "codex-cap-v-$suffix"
