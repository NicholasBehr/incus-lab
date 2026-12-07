#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]] || [[ ! $1 =~ ^[a-z][a-z0-9-]*$ ]] ||
  [[ ! $2 =~ ^[0-9a-f]{64}$ ]] || [[ ! $3 =~ ^[0-9a-f]{64}$ ]]; then
  echo "usage: $0 REMOTE CONTAINER_IMAGE_FINGERPRINT VM_IMAGE_FINGERPRINT" >&2
  exit 2
fi
remote=$1 container_image=$2 vm_image=$3
checker=$(cd "$(dirname "$0")/.." && pwd)/modules/nixos/scripts/check-service-mount.sh
incus query "${remote}:/1.0/projects/test" | jq -e '.config.restricted == "true"' >/dev/null

declare -a instances=() volumes=()
cleanup() {
  local instance volume pool
  for instance in "${instances[@]}"; do
    incus delete "${remote}:${instance}" --force --project test || true
  done
  for volume in "${volumes[@]}"; do
    pool=${volume%%:*}
    volume=${volume#*:}
    incus storage volume delete "${remote}:${pool}" "$volume" --project test || true
  done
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
  local kind=$1 image=$2 name=$3
  local primary="${name}-persist" secondary="${name}-persist-data"
  local -a vm_flag=()
  if [[ $kind == virtual-machine ]]; then vm_flag=(--vm); fi

  incus storage volume create "${remote}:fast" "$primary" size=1GiB --project test
  volumes+=("fast:$primary")
  if [[ $kind == virtual-machine ]]; then
    incus storage volume create "${remote}:bulk" "$secondary" size=1GiB --project test
    volumes+=("bulk:$secondary")
  fi
  incus init "${remote}:${image}" "${remote}:${name}" "${vm_flag[@]}" \
    -c limits.cpu=1 -c limits.memory=768MiB --project test
  instances+=("$name")
  if [[ $kind == virtual-machine ]]; then
    incus config device add "${remote}:${name}" persist disk pool=fast source="$primary" path=/persist io.bus=virtiofs --project test
    incus config device add "${remote}:${name}" persist-data disk pool=bulk source="$secondary" path=/persist-data io.bus=virtiofs --project test
  else
    incus config device add "${remote}:${name}" persist disk pool=fast source="$primary" path=/persist --project test
  fi
  incus start "${remote}:${name}" --project test
  wait_for_agent "$name"
  incus exec "${remote}:${name}" --project test -- sh -ec \
    "printf '%s\\n' test:$name:persist:$primary > /persist/.incus-service-volume; printf '%s\\n' retained > /persist/retained; touch /root/root-sentinel"
  if [[ $kind == virtual-machine ]]; then
    incus exec "${remote}:${name}" --project test -- sh -ec \
      "printf '%s\\n' test:$name:persist-data:$secondary > /persist-data/.incus-service-volume; printf '%s\\n' retained-secondary > /persist-data/retained"
  fi
  incus stop "${remote}:${name}" --project test
  incus storage volume snapshot create "${remote}:fast" "$primary" pre-rebuild --project test
  if [[ $kind == virtual-machine ]]; then
    incus storage volume snapshot create "${remote}:bulk" "$secondary" pre-rebuild --project test
  fi
  incus rebuild "${remote}:${image}" "${remote}:${name}" --project test
  incus start "${remote}:${name}" --project test
  wait_for_agent "$name"
  incus file push "$checker" "${remote}:${name}/tmp/check-service-mount.sh" --project test
  incus exec "${remote}:${name}" --project test -- sh -ec \
    "test ! -e /root/root-sentinel; test \"\$(cat /persist/retained)\" = retained; bash /tmp/check-service-mount.sh test $name persist /persist $primary $kind"
  if [[ $kind == virtual-machine ]]; then
    incus exec "${remote}:${name}" --project test -- sh -ec \
      "test \"\$(cat /persist-data/retained)\" = retained-secondary; bash /tmp/check-service-mount.sh test $name persist-data /persist-data $secondary $kind"
  fi
  echo "$kind: root replaced; independent volumes and markers retained"
  incus stop "${remote}:${name}" --project test
}

suffix="$(date +%s)-$$"
run_fixture container "$container_image" "codex-ref-c-$suffix"
run_fixture virtual-machine "$vm_image" "codex-ref-v-$suffix"
