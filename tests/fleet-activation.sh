#!/usr/bin/env bash
# Only inside the synthetic fleet fixture with three reviewed test generations.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ $(cat /etc/fleet-generation) == east && $(incus list --project prod -f json | jq length) == 0 ]]
pending=/var/lib/incus-backup/host/pending.json
marker=/var/lib/incus-backup/journals/.lifecycle
[[ ! -e $pending && ! -e $marker ]]
generation() {
  for path in /nix/var/nix/profiles/system-*-link; do
    if [[ -f $path/etc/fleet-generation && $(cat "$path/etc/fleet-generation") == "$1" ]]; then
      num=${path##*/system-}
      echo "${num%-link}"
      return
    fi
  done
  return 1
}
trial=$(generation trial)
boot=$(generation boot)
deploy host doctor
deploy host rollback "$trial" --plan
[[ ! -e $pending ]]
if deploy host rollback "$trial" <<<n; then exit 1; fi
[[ ! -e $pending ]]
# Disconnect after activation. The worker and fallback must stay on the host.
deploy host rollback "$trial" <<<y
id=$(jq -er '.id' "$pending")
[[ $(cat /etc/fleet-generation) == trial && -e $marker ]]
if deploy host confirm 00000000000000000000000000000000; then exit 1; fi
if deploy host rollback "$boot" --plan; then exit 1; fi
deploy host expire "$id"
[[ $(cat /etc/fleet-generation) == east && ! -e $pending ]]
deploy host rollback "$trial" <<<y
deploy host confirm "$(jq -er .id "$pending")"
[[ $(cat /etc/fleet-generation) == trial && ! -e $pending ]]
deploy host rollback "$boot" <<<y
[[ $(cat /etc/fleet-generation) == trial && $(jq -r .phase "$pending") == staged ]]
if deploy host confirm "$(jq -er .id "$pending")"; then exit 1; fi
deploy host pending
