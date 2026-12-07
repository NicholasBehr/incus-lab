#!/usr/bin/env bash
set -euo pipefail

binary="$1"
fixture_dir="$(mktemp -d)"
trap 'rm -rf "$fixture_dir"' EXIT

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
PATH="$fixture_dir:$PATH" "$binary" plan > "$fixture_dir/plan.json"
jq -e '.project == "prod" and
  (.instances | length) == 1 and
  (.instances[0].volumes | length) == 2 and
  (.instances[0].excluded_devices | map(.mount) | sort) == ["/", "/data"] and
  (.instances[0].violations | length) == 0' "$fixture_dir/plan.json" > /dev/null
