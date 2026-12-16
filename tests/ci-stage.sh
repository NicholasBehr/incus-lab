#!/usr/bin/env bash
set -euo pipefail

group=$1
checks=$2
flake="path:$RUNNER_TEMP/nix-source"
options=(--no-update-lock-file --fallback)
if [[ "${CI_CACHE_ENABLED:-false}" == true ]]; then
  options+=(--option extra-substituters "https://$CI_CACHE_NAME.cachix.org"
            --option extra-trusted-public-keys "$CI_CACHE_PUBLIC_KEY"
            --option connect-timeout 5 --option stalled-download-timeout 30)
fi

runner_cpus=$(nproc)
cores=$runner_cpus
# Multiple VM tests and host builds in core share the runner.
if [[ "$group" == core ]] && (( cores > 2 )); then
  cores=2
fi

selected=$(jq -er '.[]' <<<"$checks")
targets=()
while IFS= read -r check; do
  targets+=("$flake#checks.x86_64-linux.$check")
done <<<"$selected"
printf 'Building %s checks on %s CPUs with %s jobs and %s cores per build\n' \
  "${#targets[@]}" "$runner_cpus" 2 "$cores"
printf '%s\n' "$selected"

python3 tests/ci-nix.py "$group" build "${options[@]}" --max-jobs 2 --cores "$cores" \
  --no-link --print-out-paths "${targets[@]}" >"$RUNNER_TEMP/check-outputs"
