#!/usr/bin/env bash
# Run only on a disposable Incus host. No NIC, external volumes or real keys.
set -euo pipefail
umask 077
[[ $# == 2 && -f /etc/incus-backup-synthetic-host-lab ]]
kind=$1
release=$(realpath "$2")
roles=(persist)
nesting=false
probe=application
case "$kind" in
  immich|nextcloud|paperless|media-library) roles+=(data) ;;
  t3code) nesting=true ;;
  kafka) probe=broker ;;
  home-assistant|prowlarr|radarr|sonarr|recyclarr|jellyfin) ;;
  *) echo "Unsupported release guest" >&2; exit 1 ;;
esac
cd "$release"
fingerprint=$(cat metadata.tar.xz rootfs.tar.xz | sha256sum | cut -d' ' -f1)
work=$(mktemp -d)
name="offline-$kind-${RANDOM}"
localTest() { incus --force-local --project test "$@"; }
guest() { localTest exec "$name" -- "/run/current-system/sw/bin/$1" "${@:2}"; }
created=false
imported=false
volumes=()
# shellcheck disable=SC2329
cleanup() {
  local result=$?
  trap - EXIT
  if "$created"; then
    if (( result != 0 )); then
      guest systemctl --no-pager --failed || true
      if [[ $kind == kafka ]]; then guest journalctl -b -u kafka -u kafka-topics -n 40 --no-pager || true; fi
      guest guest-health --json || true
    fi
    localTest delete "$name" --force || result=1
  fi
  for volume in "${volumes[@]}"; do
    localTest storage volume delete fast "$volume" || result=1
  done
  if "$imported"; then localTest image delete "$fingerprint" || result=1; fi
  rm -rf "$work"
  exit "$result"
}
trap cleanup EXIT
if ! localTest image info "$fingerprint" >/dev/null 2>&1; then
  localTest image import metadata.tar.xz rootfs.tar.xz
  imported=true
fi
localTest init "$fingerprint" "$name" --no-profiles --storage fast -d root,size=14GiB -c limits.cpu=2 -c limits.memory=4GiB \
  -c user.service.project=test -c "user.service.kind=$kind" -c security.guestapi=true \
  -c security.privileged=false -c "security.nesting=$nesting"
created=true
for role in "${roles[@]}"; do
  volume="$name-$role"
  localTest storage volume create fast "$volume" --type filesystem zfs.block_mode=false size=2GiB
  volumes+=("$volume")
  localTest config device add "$name" "$role" disk pool=fast source="$volume" path="/$role"
done
localTest list "$name" --format json | jq -e --arg image "$fingerprint" '
  length == 1 and (.[0] |
    .config["volatile.base_image"] == $image and
    (.expanded_devices | all(.type == "disk")))' >/dev/null
localTest start "$name"
for _ in {1..60}; do
  if guest guest-state identity >/dev/null 2>&1; then break; fi
  sleep 2
done
# Let the empty-volume boot finish failing its persistence guard before
# initialization. Otherwise restart may interrupt first-time KRaft formatting.
if [[ $kind == kafka ]]; then
  state=$(guest systemctl is-system-running --wait || true)
  [[ $state == running || $state == degraded ]]
fi
guest guest-state prepare --initialize
if [[ $kind == radarr || $kind == sonarr ]]; then
  guest mkdir -p "/persist/$kind"
  guest env "${kind}_eventtype=Download" /run/current-system/sw/bin/jellyfin-notify
fi
localTest restart "$name" --timeout 120
deadline=$((SECONDS + 300))
while (( SECONDS < deadline )); do
  if guest guest-health --json 2>/dev/null | jq -e --arg probe "$probe" '
      (.status=="healthy" or .status=="degraded") and .checks.persistence=="healthy" and .checks[$probe]=="healthy"' >/dev/null; then
    # The embedded commands run in the guest.
    # shellcheck disable=SC2016
    guest bash -ec '
      test ! -e /sys/class/net/eth0
      for unit in tailscaled service-tailscale-activate service-tailscale-serve; do
        test "$(/run/current-system/sw/bin/systemctl show "$unit.service" -p ActiveState --value)" = inactive
      done
    '
    case "$kind" in
      immich|nextcloud|paperless)
        guest test -f /data/.incus-service-volume
        guest mountpoint -q /data
        ;;
      jellyfin)
        guest systemctl is-active --quiet jellyfin-video
        guest test ! -e /persist/jellyfin-video/baseline
        guest grep -Fx '<HardwareAccelerationType>none</HardwareAccelerationType>' /persist/jellyfin-video/encoding.xml
        guest systemctl is-active --quiet jellyfin-trial
        guest test -s /var/cache/jellyfin-trial/state/data/jellyfin.db
        guest curl -fsS --max-time 10 http://127.0.0.1:8096/Library/VirtualFolders | jq -e '
          sort_by(.Name) | map([.Name, .CollectionType, .Locations]) == [
            ["Movies", "movies", ["/data/movies"]],
            ["TV Shows", "tvshows", ["/data/tv"]]
          ]' >/dev/null
        guest test ! -e /persist/jellyfin/root/default
        guest test -s /persist/library-reader/identity
        guest test ! -e /persist/jellyfin-events/key
        guest test ! -e /persist/jellyfin-events/pending
        guest bash -ec '! systemctl is-active --quiet library-reader jellyfin jellyfin-refresh-{radarr,sonarr}.socket jellyfin-scan-key.timer'
        # Check the migrated trial schema without issuing a credential.
        # shellcheck disable=SC2016
        guest bash -ec '
          sqlite=(/nix/store/*-sqlite-*-bin/bin/sqlite3)
          "${sqlite[0]}" -readonly /var/cache/jellyfin-trial/state/data/jellyfin.db \
            "SELECT Name, AccessToken, DateCreated, DateLastActivity FROM ApiKeys LIMIT 0"
        '
        ;;
      radarr|sonarr|media-library)
        if [[ $kind != media-library ]]; then
          guest test -f "/persist/$kind/.jellyfin-pending"
          guest bash -ec '! systemctl is-active --quiet jellyfin-{connect,notify}.{path,service}'
        fi
        if [[ $kind == media-library ]]; then guest test -f /data/.incus-service-volume; fi
        guest test -s /persist/library-keys/identity
        guest bash -ec '! systemctl is-active --quiet library-mount library-sftp'
        ;;
    esac
    if [[ $kind == recyclarr ]]; then
      guest systemctl is-active --quiet recyclarr-check
      [[ $(guest systemctl show recyclarr.timer -p ActiveState --value) == inactive ]]
      [[ $(guest systemctl show recyclarr.service -p ActiveState --value) == inactive ]]
      guest test -x /run/current-system/sw/bin/media-policy
      [[ $(guest systemctl show media-policy-audit.timer -p ActiveState --value) == inactive ]]
      [[ $(guest systemctl show media-policy-audit.service -p ActiveState --value) == inactive ]]
      guest test -d /persist/recyclarr/state
    fi
    if [[ $kind == kafka ]]; then
      # The offline release must start a real broker and authenticate a
      # fresh, synthetic SCRAM credential without a tailnet or TLS secrets.
      secret=$(openssl rand -hex 32)
      printf '%s' "$secret" | guest kafka-enroll apply incus-lab-a --loopback
      printf '%s' "$secret" | guest kafka-enroll probe incus-lab-a
      replacement=$(openssl rand -hex 32)
      printf '%s' "$replacement" | guest kafka-enroll apply incus-lab-b --loopback
      guest kafka-enroll revoke incus-lab-a
      guest systemctl restart kafka kafka-topics
      printf '%s' "$replacement" | guest kafka-enroll probe incus-lab-b
      if printf '%s' "$secret" | guest kafka-enroll probe incus-lab-a; then
        echo "Revoked publisher still has access" >&2
        exit 1
      fi
      github=$(openssl rand -hex 32)
      printf '%s' "$github" | guest kafka-enroll apply github-release-a --loopback
      printf '%s' "$github" | guest kafka-enroll probe github-release-a
      reader=$(openssl rand -hex 32)
      printf '%s' "$reader" | guest kafka-enroll apply observe-t3-lab-a --loopback
      printf '%s' "$reader" | guest kafka-enroll probe observe-t3-lab-a
      guest kafka-enroll revoke observe-t3-lab-a
      guest kafka-enroll revoke github-release-a
      guest kafka-enroll revoke incus-lab-b
    fi
    guest guest-health --json
    localTest stop "$name" --timeout 120
    echo "Verified $kind $fingerprint offline"
    exit 0
  fi
  sleep 2
done
echo "Guest health did not pass for $kind $fingerprint" >&2
exit 1
