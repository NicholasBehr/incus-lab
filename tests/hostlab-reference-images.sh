#!/usr/bin/env bash
# Boot and rebuild the actual NixOS artifacts, with real startup guards.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $# == 3 ]]
runner=$1 container=$2 vm=$3
for name in reference-container reference-vm; do
  if incus info "$name" --project test >/dev/null 2>&1; then exit 1; fi
  if incus storage volume show fast "$name-persist" --project test >/dev/null 2>&1; then exit 1; fi
done
created=()
script=$(mktemp)
cleanup() {
  rm -f "$script"
  for name in "${created[@]}"; do
    incus delete "$name" --force --project test || true
    incus storage volume delete fast "$name-persist" --project test || true
  done
}
trap cleanup EXIT
wait_agent() {
  for _ in {1..120}; do
    if incus exec "$1" --project test -- true 2>/dev/null; then return; fi
    sleep 1
  done
  return 1
}
for kind in container vm; do
  name=reference-$kind image=$container root_size=4GiB
  args=() disk=()
  if [[ $kind == vm ]]; then image=$vm; root_size=6GiB; args=(--vm -c security.secureboot=false); disk=(io.bus=virtiofs); fi
  incus init "$image" "$name" --project test "${args[@]}" -c limits.memory=1GiB -c limits.cpu=1 -d root,size="$root_size"
  created+=("$name")
  incus storage volume create fast "$name-persist" --project test size=256MiB
  incus config device add "$name" persist disk pool=fast source="$name-persist" path=/persist "${disk[@]}" --project test
  incus start "$name" --project test
  wait_agent "$name"
  if incus exec "$name" --project test -- systemctl start reference-http.service; then
    echo 'application accepted unmarked persistence' >&2; exit 1
  fi
  incus exec "$name" --project test -- sh -lec "
    printf '%s\n' test:$name:persist:$name-persist >/persist/.incus-service-volume
    mkdir -p /persist/state /persist/tailscale
    echo retained-service >/persist/state/index.html
    echo synthetic-identity >/persist/tailscale/test-identity
    touch /root/root-sentinel
    systemctl reset-failed
    systemctl start reference-http.service
  "
  # Commands execute as a synchronous child of the production lifecycle wrapper.
  cat >"$script" <<'SH'
set -euo pipefail
name=$1 image=$2
incus stop "$name" --project test --timeout 90
incus snapshot create "$name" instance-blocker --project test
if incus rebuild "$image" "$name" --project test; then echo 'instance snapshot did not block rebuild' >&2; exit 1; fi
incus snapshot delete "$name" instance-blocker --project test
incus storage volume snapshot create fast "$name-persist" pre-rebuild --project test
incus rebuild "$image" "$name" --project test
incus start "$name" --project test
for _ in {1..120}; do
  if incus exec "$name" --project test -- true 2>/dev/null; then break; fi
  sleep 1
done
incus exec "$name" --project test -- sh -lec '
  test ! -e /root/root-sentinel
  test "$(cat /persist/tailscale/test-identity)" = synthetic-identity
  systemctl start reference-http.service
  systemctl is-active --quiet reference-http.service
'
python=$(incus exec "$name" --project test -- systemctl show reference-http.service -p ExecStart --value | sed -n 's/.*path=\([^ ;]*\).*/\1/p')
incus exec "$name" --project test -- "$python" -c 'import urllib.request; assert b"retained-service" in urllib.request.urlopen("http://127.0.0.1:8080/").read()'
SH
  "$runner" with-lock -- bash "$script" "$name" "$image" </dev/null
  # A mounted but wrongly marked volume must prevent application restart.
  incus exec "$name" --project test -- sh -lec 'echo wrong-volume >/persist/.incus-service-volume; systemctl stop reference-http.service'
  if incus exec "$name" --project test -- systemctl start reference-http.service; then exit 1; fi
  incus stop "$name" --project test --timeout 90
  printf '%s artifact: missing/wrong marker rejected; root rebuilt under lifecycle lock; identity and HTTP state retained\n' "$kind"
done
