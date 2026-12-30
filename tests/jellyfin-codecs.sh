#!/usr/bin/env bash
# Run in a disposable offline Jellyfin guest with a real Intel render node.
# Exercise the packaged boot probe against scratch state only.
set -euo pipefail
export PATH=/run/current-system/sw/bin:$PATH
guest-state identity | grep -q '"project":"test"'
[[ -c /dev/dri/renderD128 && ! -e /sys/class/net/eth0 ]]
systemctl is-active --quiet jellyfin-video
program=$(readlink -f "$(command -v jellyfin-codecs)")
clips=$(dirname "$(dirname "$program")")/share/clips
mapfile -t drivers < <(systemctl show jellyfin-video -p Environment --value | tr ' ' '\n' | grep -E '^(LIBVA_|ONEVPL_|OCL_)')
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
chmod 0711 .
mkdir state
chown jellyfin-video:jellyfin-video state
umask 022
cp -r "$clips" damaged
# Simulate an upgrade where the previously working VC-1 decoder can't
# consume its sample. Use a private copy, never alter the packaged clip.
chmod u+w damaged/vc1
printf 'invalid' >damaged/vc1
cd state
probe() {
  runuser -u jellyfin-video -g jellyfin-video -G render -- env "${drivers[@]}" "$program" probe "$1"
}
probe "$clips"
cmp baseline /persist/jellyfin-video/baseline
cmp encoding.xml /persist/jellyfin-video/encoding.xml
grep -qx vc1 baseline
if probe "$work/damaged"; then
  echo 'A decode regression was accepted' >&2
  exit 1
fi
cmp baseline /persist/jellyfin-video/baseline
cmp encoding.xml /persist/jellyfin-video/encoding.xml
if grep -qx vc1 latest; then exit 1; fi
# Simulate a previous release without VC-1 support. A successful upgrade
# must enable the newly working decoder and advance the baseline.
mv latest baseline
probe "$clips"
cmp baseline /persist/jellyfin-video/baseline
grep -Fx '<string>vc1</string>' encoding.xml
