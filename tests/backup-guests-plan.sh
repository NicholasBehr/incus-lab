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
PATH="$fixture_dir:$PATH" "$binary" run --plan > "$fixture_dir/plan.json"
jq -e '.project == "prod" and
  (.instances | length) == 1 and
  (.instances[0].volumes | length) == 2 and
  (.instances[0].excluded_devices | map(.mount) | sort) == ["/", "/data"] and
  (.instances[0].violations | length) == 0' "$fixture_dir/plan.json" > /dev/null

PATH="$fixture_dir:$PATH" "$binary" run app --plan > "$fixture_dir/scoped.json"
jq -e '.project == "prod" and (.instances | map(.name)) == ["app"] and
  (.pool_resources | keys) == ["bulk", "fast"]' "$fixture_dir/scoped.json" > /dev/null
if PATH="$fixture_dir:$PATH" "$binary" run missing --plan; then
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
