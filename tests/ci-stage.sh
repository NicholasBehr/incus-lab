#!/usr/bin/env bash
set -euo pipefail

shard=$1
flake="path:$RUNNER_TEMP/nix-source"
options=(--no-update-lock-file)

runner_cpus=$(nproc)
case "$shard" in
  # The two longest Paperless dependencies are Go builds that run mostly alone.
  paperless) cores=$runner_cpus ;;
  core) cores=2 ;;
  *) printf 'Unknown CI shard %s\n' "$shard" >&2; exit 2 ;;
esac

# The two selections are complementary. New checks are picked up automatically.
attributes="$flake#checks.x86_64-linux"
inventory="$RUNNER_TEMP/checks.json"
python3 tests/ci-nix.py inventory eval --json "${options[@]}" "$attributes" --apply builtins.attrNames >"$inventory"
selected=$(jq -er --arg shard "$shard" '
  map(select(test("^paperless($|-)") == ($shard == "paperless")))
  | select(length > 0) | .[]
' "$inventory")
targets=()
while IFS= read -r check; do
  targets+=("$attributes.$check")
done <<<"$selected"
printf 'Building %s checks on %s CPUs with %s jobs and %s cores per build\n' \
  "${#targets[@]}" "$runner_cpus" 2 "$cores"
printf '%s\n' "$selected"

python3 tests/ci-nix.py "$shard" build "${options[@]}" --max-jobs 2 --cores "$cores" --no-link "${targets[@]}"
