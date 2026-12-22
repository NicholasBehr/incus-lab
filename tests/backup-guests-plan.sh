#!/usr/bin/env bash
set -euo pipefail

binary="$1"
"$binary" maintenance --help | grep -F 'fleet lifecycle lock'
"$binary" enroll --help | grep -F 'backup-guests enroll NAME'
"$binary" --help | grep -F 'restore PROJECT'
"$binary" restore --help | grep -F 'Other Borg restores require separate credentials'
"$binary" restore --help | grep -F 'restore prod NAME --latest [--plan]'
"$binary" verify --help | grep -F -- '--compare'

fixture_dir="$(mktemp -d)"
trap 'if [[ -n ${server:-} ]]; then kill "$server"; fi; rm -rf "$fixture_dir"' EXIT

printf '#!%s\n' "$(command -v bash)" > "$fixture_dir/incus"
cat >> "$fixture_dir/incus" <<'SH'
set -euo pipefail
[[ "$1" == --force-local && "$2" == query ]]
case "$3" in
  '/1.0/instances?recursion=1&project=prod')
    cat <<'JSON'
[{"name":"app","project":"prod","type":"virtual-machine","status":"Stopped","ephemeral":false,
  "expanded_devices":{
    "root":{"type":"disk","path":"/","pool":"fast"},
    "persist":{"type":"disk","path":"/persist","pool":"fast","source":"app-persist","io.bus":"virtiofs"},
    "persist-data":{"type":"disk","path":"/persist-data","pool":"bulk","source":"app-persist-data","io.bus":"virtiofs"},
    "external":{"type":"disk","path":"/data","pool":"bulk","source":"external"}
  }}]
JSON
    ;;
  '/1.0/storage-pools/fast/volumes/custom/app-persist?project=prod')
    cat <<'JSON'
{"name":"app-persist","project":"prod","type":"custom","content_type":"filesystem",
 "config":{},"used_by":["/1.0/instances/app?project=prod"]}
JSON
    ;;
  '/1.0/storage-pools/bulk/volumes/custom/app-persist-data?project=prod')
    cat <<'JSON'
{"name":"app-persist-data","project":"prod","type":"custom","content_type":"filesystem",
 "config":{},"used_by":["/1.0/instances/app?project=prod"]}
JSON
    ;;
  '/1.0/storage-pools/fast/resources'|'/1.0/storage-pools/bulk/resources')
    printf '%s\n' '{"space":{"total":10000000000,"used":1000000}}'
    ;;
  '/1.0/storage-pools/fast')
    printf '%s\n' '{"name":"fast","driver":"zfs","config":{}}'
    ;;
  '/1.0/storage-pools/bulk')
    printf '%s\n' '{"name":"bulk","driver":"zfs","config":{}}'
    ;;
  *)
    printf 'unexpected Incus query: %s\n' "$3" >&2
    exit 1
    ;;
esac
SH
chmod +x "$fixture_dir/incus"
python3 "$3" "$fixture_dir/socket" plan "$fixture_dir/incus" &
server=$!
for _ in {1..100}; do
  [[ -S $fixture_dir/socket ]] && break
  sleep 0.05
done
[[ -S $fixture_dir/socket ]]
export NIX_REDIRECTS="/var/lib/incus/unix.socket=$fixture_dir/socket"
export LD_PRELOAD="$2"
"$binary" run --plan > "$fixture_dir/plan.json"
jq -e '.project == "prod" and
  (.instances | length) == 1 and
  (.instances[0].volumes | length) == 2 and
  (.instances[0].excluded_devices | map(.mount) | sort) == ["/", "/data"] and
  (.instances[0].violations | length) == 0' "$fixture_dir/plan.json" > /dev/null

"$binary" run app --plan > "$fixture_dir/scoped.json"
jq -e '.project == "prod" and (.instances | map(.name)) == ["app"] and
  (.pool_resources | keys) == ["bulk", "fast"]' "$fixture_dir/scoped.json" > /dev/null
if "$binary" run missing --plan; then
  echo 'missing service accepted' >&2
  exit 1
fi
for legacy in plan run-service catalog prune-dry-run; do
  if "$binary" "$legacy" >/dev/null 2>&1; then
    echo "retired command accepted: $legacy" >&2
    exit 1
  fi
done
if "$binary" run prod app --plan; then
  echo 'extra project argument accepted' >&2
  exit 1
fi
