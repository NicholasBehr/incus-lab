#!/usr/bin/env bash
# Exercise real discovery and per-service failure isolation on synthetic prod.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 2 ]]
runner=$1 image=$2
name=hostlab-primary-only
bad=hostlab-invalid-ephemeral
other=hostlab-excluded
for entry in "prod:$name" "prod:$bad" "test:$other"; do
  project=${entry%%:*} guest=${entry#*:}
  if incus info "$guest" --project "$project" >/dev/null 2>&1; then exit 1; fi
done
if incus storage volume show fast "$name-persist" --project prod >/dev/null 2>&1; then exit 1; fi
cleanup() {
  incus delete "$name" --force --project prod 2>/dev/null || true
  incus delete "$bad" --force --project prod 2>/dev/null || true
  incus delete "$other" --force --project test 2>/dev/null || true
  incus storage volume delete fast "$name-persist" --project prod 2>/dev/null || true
  systemctl reset-failed backup-guests.service || true
}
trap cleanup EXIT
incus init "$image" "$name" --project prod -c limits.memory=256MiB
incus storage volume create fast "$name-persist" --project prod size=128MiB
incus config device add "$name" persist disk pool=fast source="$name-persist" path=/persist --project prod
incus start "$name" --project prod
incus exec "$name" --project prod -- sh -ec 'echo primary-only >/persist/marker'
incus launch "$image" "$bad" --ephemeral --project prod -c limits.memory=256MiB
# Images are project-specific; copy the cached image into the synthetic test.
if ! incus image info "$image" --project test >/dev/null 2>&1; then
image_work=$(mktemp -d)
incus image export "$image" "$image_work/image" --project prod
incus image import "$image_work"/image* --project test
rm -rf "$image_work"
fi
incus launch "$image" "$other" --project test -c limits.memory=256MiB
plan=$(mktemp)
trap 'rm -f "$plan"; cleanup' EXIT
if "$runner" run --plan >"$plan"; then echo 'invalid ephemeral service was accepted' >&2; exit 1; fi
jq -e --arg name "$name" --arg bad "$bad" --arg other "$other" '
  ([.instances[] | select(.name == $name) | .volumes | length] == [1]) and
  ([.instances[] | select(.name == $bad) | .violations[] | contains("ephemeral")] | any) and
  all(.instances[]; .name != $other)' "$plan" >/dev/null
if systemctl start backup-guests.service; then echo 'partial failure was hidden' >&2; exit 1; fi
journal=$(find /var/lib/incus-backup/journals -path "*/prod-$name-*/state.json" | sort | tail -1)
[[ -n $journal && $(jq -r .phase "$journal") == cleaned ]]
[[ $(incus list --project prod --format json | jq -r --arg name "$bad" '.[] | select(.name == $name) | .status') == Running ]]
[[ $(incus list --project test --format json | jq -r --arg name "$other" '.[] | select(.name == $name) | .status') == Running ]]
if find /var/lib/incus-backup/journals -name "prod-$bad-*" | grep -q .; then exit 1; fi
printf 'primary-only backup succeeded; invalid ephemeral production and test guests stayed untouched\n'
