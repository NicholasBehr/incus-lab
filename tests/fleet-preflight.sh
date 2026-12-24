#!/usr/bin/env bash
# Run inside the disposable east VM after hostlab-instances.py.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ $(cat /etc/fleet-generation) == east ]]
[[ $(incus list --project prod -f csv -c n | sort) == $'hostlab-app\nhostlab-db\nhostlab-stopped' ]]

report=$(deploy host doctor)
grep -F 'Backup preflight   3 protected   remote catalogs and images matched' <<<"$report"
if grep -q 'hostlab-app' <<<"$report"; then exit 1; fi
grep -q 'hostlab-app' <<<"$(backup-guests doctor)"
local_report=$(INCUS_HOST_PREFLIGHT=1 backup-guests health)
grep -F '3 protected   local evidence only' <<<"$local_report"
INCUS_HOST_PREFLIGHT=1 backup-guests health --json | jq -e '.healthy and (.services | length == 3)'

# A real lifecycle exclusion must still fail with service-level diagnostics.
# Expand the health command and $report in the child after it acquires the lock.
# shellcheck disable=SC2016
backup-guests with-lock -- bash -ec '
  if report=$(INCUS_HOST_PREFLIGHT=1 backup-guests health 2>&1); then exit 1; fi
  grep -q "hostlab-app" <<<"$report"
  grep -q "protection requires attention" <<<"$report"
  if grep -q "Backup preflight" <<<"$report"; then exit 1; fi
'
echo "PASS compact host preflight, detailed doctor, JSON and blocked health"
