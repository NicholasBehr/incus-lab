#!/usr/bin/env bash
# Run the manifest step with synthetic, already checked output paths.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
awk '/^      - uses: actions\/attest@/ { exit }
     /^        run: \|$/ { script=1; next }
     script { sub(/^          /, ""); print }' .github/workflows/build-host.yml >"$work/manifest"
cd "$work"
hash=$(printf 'x%.0s' {1..32})
system="/nix/store/$hash-nixos-system-incus-lab-26.11.20261212.ff8c166"
export SYSTEM_PATH="$system"
for size in 40 64; do
  GITHUB_SHA=$(printf '%0*d' "$size" 1)
  export GITHUB_SHA
  bash manifest
  jq -e '. == {revision:env.GITHUB_SHA, system:env.SYSTEM_PATH}' release/host.json >/dev/null
  mv release "release-$size"
done
if GITHUB_SHA=unknown bash manifest; then exit 1; fi
for invalid in "" "$system/subdir" "${system/incus-lab/gateway}" "${system/incus-lab/incus-lab-vm}" "$system"$'\nextra'; do
  if SYSTEM_PATH="$invalid" bash manifest; then exit 1; fi
done
test ! -e release
echo 'PASS revision-bound Incus host manifests and invalid output rejection'
