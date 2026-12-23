#!/usr/bin/env bash
# Render provider user data only after checking the exact published bytes.
set -euo pipefail
umask 077
if [[ $# != 4 || ! $1 =~ ^[0-9a-f]{40}([0-9a-f]{24})?$ ]]; then
  echo 'Usage: bash hosts/incus-cloud/prepare.sh FULL_COMMIT RELEASE_DIRECTORY TRUSTED_PUBLIC_KEY NEW_OUTPUT_DIRECTORY' >&2
  exit 2
fi
revision=$1
release=$2
signer=$3
output=$4
[[ ! -e $output && ! -L $output ]] || { echo "Choose a new output directory" >&2; exit 1; }
[[ $(git rev-parse --verify HEAD) == "$revision" ]] || { echo "Check out the reviewed revision first" >&2; exit 1; }
git merge-base --is-ancestor "$revision" origin/main
[[ -z $(git status --porcelain --untracked-files=normal) ]] || { echo "Use a clean checkout and a release directory outside it" >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
python3 hosts/incus-cloud/installer/manifest.py "$revision" "$release/installer.tar" >"$work/expected.json"
cmp "$work/expected.json" "$release/manifest.json"
nix run --no-update-lock-file path:.#deploy -- host bootstrap incus-cloud \
  --revision "$revision" --release "$release" --signer "$signer" >"$work/cloud-init.yml"
grep -qx '#cloud-config' "$work/cloud-init.yml"
url="https://github.com/NicholasBehr/incus-lab/releases/download/cloud-$revision/installer.tar"
grep -Fq "$url" "$work/cloud-init.yml"
echo "Checking public availability of the signed installer (one installer download)" >&2
curl --proto '=https' --proto-redir '=https' --fail --silent --show-error --location \
  --connect-timeout 15 --max-time 1800 --max-filesize "$(wc -c < "$release/installer.tar" | tr -d ' ')" \
  "$url" | cmp - "$release/installer.tar"
mkdir -- "$output"
cp "$release/manifest.json" "$release/manifest.json.sig" "$output/"
cp docs/incus-cloud.md docs/host-lifecycle.md docs/kafka-pilot.md "$output/"
cp "$work/cloud-init.yml" "$output/"
echo "Verified release $revision. Paste $output/cloud-init.yml into a fresh Debian server only."
