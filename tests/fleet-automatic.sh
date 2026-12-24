#!/usr/bin/env bash
# Replace only external release discovery/build with a pinned fixture generation.
# Run after hostlab-deploy.py stopped-proof on a disposable fleet-host machine.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ -f /etc/incus-automatic-host && ! -f /var/lib/incus-backup/automatic-paused ]]
since=$(cat /run/auto-since)
[[ $since =~ ^[1-9][0-9]+$ ]]
root=/var/lib/incus-backup/host
[[ ! -e $root/automatic.json && ! -e $root/pending.json ]]
from=$(readlink -f /run/current-system)
target=$(readlink -f "$1")
[[ $target == /nix/store/* && -f $target/etc/incus-backup-synthetic-host-lab ]]
[[ $(readlink -f /nix/var/nix/profiles/system) == "$from" ]]
case "$(cat /etc/fleet-generation):$(cat "$target/etc/fleet-generation")" in
  east:trial) boot=false ;;
  trial:boot) boot=true ;;
  *) echo "Expected east to trial or trial to boot" >&2; exit 1 ;;
esac
id=$(tr -d '-' </proc/sys/kernel/random/uuid)
install -d -m700 "$root"
umask 077
jq -n --arg id "$id" --arg since "$since" --arg machine "$(cat /etc/machine-id)" \
  --arg from "$from" --arg target "$target" --argjson boot "$boot" \
  --arg boot_id "$(cat /proc/sys/kernel/random/boot_id)" \
  '{ $id, $since, $machine, $from, $target, $boot, $boot_id, revision:"fixture" }' > "$root/$id.plan"
trap 'rm -f "$root/$id.plan"' EXIT
roster() {
  incus list --project prod -f json |
    jq -cer 'map([.name,.status,.config["volatile.uuid"],.config["boot.autostart"],.state.pid]) | sort | select(length>0)'
}
before=$(roster)
cmd=(/run/current-system/sw/bin/backup _machine automatic "$id")
if backup-guests with-lock --wait --require-fleet 1 -- "${cmd[@]}"; then
  echo "Accepted a stale fleet receipt" >&2
  exit 1
fi
[[ ! -e $root/automatic.json && ! -e /var/lib/incus-backup/journals/.lifecycle ]]
backup-guests with-lock --wait --require-fleet "$since" -- "${cmd[@]}" &
worker=$!
if [[ $boot == false ]]; then
  # Outside readers can see local protection but cannot satisfy a health gate.
  for _ in {1..120}; do
    if jq -e '.phase=="validating"' "$root/pending.json" >/dev/null 2>&1; then break; fi
    kill -0 "$worker" 2>/dev/null || break
    sleep 0.5
  done
  if health=$(backup health --json); then exit 1; fi
  jq -e --arg id "$id" '.healthy == false and .host_operation.id == $id' <<<"$health"
  deploy status --json | jq -e --arg id "$id" 'length > 0 and all(.[];
    .host_operation.id == $id and .action=="wait" and .automatic=="held")'
fi
wait "$worker"
[[ $(roster) == "$before" && $(readlink -f /nix/var/nix/profiles/system) == "$target" ]]
if [[ $boot == true ]]; then
  jq -e --arg id "$id" '.phase=="rebooting" and .id==$id' "$root/automatic.json"
  [[ $(readlink -f /run/current-system) == "$from" ]]
  echo "Staged $id. Reboot the disposable VM and inspect incus-host-resume and $root/$id.json."
else
  [[ ! -e $root/automatic.json && $(readlink -f /run/current-system) == "$target" ]]
  jq -e '.phase=="confirmed"' "$root/$id.json"
  echo "Live activation preserved all run states, PIDs and autostart settings."
fi
