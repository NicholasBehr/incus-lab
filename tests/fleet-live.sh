#!/usr/bin/env bash
# Substitute only the signed build and approval in the empty disposable lab.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ $(incus list --project prod -f json | jq length) == 0 ]]
root=/var/lib/incus-backup/host
marker=/var/lib/incus-backup/journals/.lifecycle
[[ ! -e $root/pending.json && ! -e $root/automatic.json && ! -e $marker ]]
profile=/nix/var/nix/profiles/system
from=$(readlink -f /run/current-system)
target=$(readlink -f "$1")
[[ $target == /nix/store/* && -f $target/etc/incus-backup-synthetic-host-lab ]]
[[ $(readlink -f "$profile") == "$from" ]]
case "$(cat /etc/fleet-generation):$(cat "$target/etc/fleet-generation")" in
  east:trial)
    deploy host pause
    deploy host pause
    if deploy host resume <<<n; then exit 1; fi
    [[ -f /var/lib/incus-backup/automatic-paused ]]
    deploy host resume <<<y
    [[ ! -e /var/lib/incus-backup/automatic-paused ]]
    fail=false ;;
  trial:failedlive) fail=true ;;
  *) exit 1 ;;
esac
install -d -m700 "$root"
umask 077
id=$(tr -d '-' </proc/sys/kernel/random/uuid)
ln -s "$from" "/nix/var/nix/gcroots/incus-host-$id-from"
ln -s "$target" "/nix/var/nix/gcroots/incus-host-$id-target"
jq -n --arg id "$id" --arg machine "$(cat /etc/machine-id)" \
  --arg from "$from" --arg target "$target" \
  --arg boot_id "$(cat /proc/sys/kernel/random/boot_id)" \
  '{ $id, $machine, $from, $target, $boot_id, revision:"fixture", boot:false,
     self_confirm:true, phase:"prepared", guests:{} }' > "$root/pending.json"
if backup-guests with-lock -- /run/current-system/sw/bin/backup _machine apply "$id"; then
  [[ $fail == false && ! -e $marker && ! -e $root/pending.json ]]
  jq -e '.phase=="confirmed"' "$root/$id.json"
  [[ $(readlink -f "$profile") == "$target" && $(readlink -f /run/current-system) == "$target" ]]
else
  [[ $fail == true && -e $marker ]]
  jq -e '.phase=="failed-restored"' "$root/pending.json"
  [[ $(readlink -f "$profile") == "$from" && $(readlink -f /run/current-system) == "$from" ]]
  deploy host pending
fi
