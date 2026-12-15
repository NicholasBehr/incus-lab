#!/usr/bin/env bash
set -euo pipefail

stage=$1
shift
flake="path:$RUNNER_TEMP/nix-source"
options=(--no-update-lock-file --print-build-logs)
if (( $# )); then
  targets=()
  for check in "$@"; do
    targets+=("$flake#checks.x86_64-linux.$check")
  done
  command=(nix build --no-link "${targets[@]}")
else
  # Always finish with the complete flake, including any newly added checks.
  command=(nix flake check "$flake")
fi

log="$RUNNER_TEMP/nix-check-$stage.log"
status=0
SECONDS=0
"${command[@]}" "${options[@]}" >"$log" 2>&1 || status=$?
elapsed=$SECONDS
result=passed
if (( status )); then
  result=failed
fi
printf '* %s %s in %ds\n' "$stage" "$result" "$elapsed" | tee -a "$GITHUB_STEP_SUMMARY"
if (( status )); then
  # Bound both very long lines and very noisy builds.
  tail -c 32768 "$log" | tail -n 100
  exit "$status"
fi
