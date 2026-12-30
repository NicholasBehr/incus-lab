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
HOSTS=$(jq -cn --arg hash "/nix/store/$hash" --arg system "$system" '
  {"incus-lab":{system:$system,profiles:{physical:$system},iso:($hash+"-incus-lab-installer.iso")},
   gateway:{system:($hash+"-nixos-system-unnamed-26.11"),profiles:{sda:($hash+"-nixos-system-unnamed-26.11")},iso:($hash+"-gateway-installer.iso")}}')
export HOSTS
for size in 40 64; do
  GITHUB_SHA=$(printf '%0*d' "$size" 1)
  export GITHUB_SHA
  bash manifest
  jq -e --arg system "$system" '. == {revision:env.GITHUB_SHA, system:$system}' release/host.json >/dev/null
  jq -e '. == {schema:1,revision:env.GITHUB_SHA,hosts:(env.HOSTS|fromjson)}' release/hosts.json >/dev/null
  mv release "release-$size"
done
if GITHUB_SHA=unknown bash manifest; then exit 1; fi
count=0
for invalid in 'del(.gateway.profiles.sda)' 'del(.gateway)' 'del(.["incus-lab"])' '.gateway.iso=.["incus-lab"].iso' \
  '.gateway.iso+="\n"' '.gateway.system+="net/../../invalid"' '.gateway.extra=true' \
  '.["incus-lab"].system=.gateway.system' '.["incus-lab"].system|=sub("incus-lab";"incus-lab-vm")'; do
  if HOSTS=$(jq -c "$invalid" <<<"$HOSTS") bash manifest; then exit 1; fi
  test ! -e release/host.json
  mv release "rejected-$((++count))"
done
echo 'PASS shared host manifests, legacy client projection and malformed input rejection'
