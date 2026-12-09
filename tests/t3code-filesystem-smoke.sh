#!/usr/bin/env bash
set -euo pipefail

# Run as root inside a disposable T3 guest. Inspect the live service mount
# namespace as its unprivileged UID; a plain root shell does not see the unit's
# InaccessiblePaths or ReadWritePaths.
test -f /run/t3code-disposable-test
state=/var/lib/t3code/.t3/userdata
sentinel="$state/synthetic-mount-probe-$$"
scratch="$state/synthetic-write-probe-$$"
workspaceScratch="/var/lib/t3code/projects/synthetic-workspace-write-$$"
deniedScratch="/var/lib/t3code/.t3/synthetic-denied-write-$$"
trap 'rm -f "$sentinel" "$scratch" "$workspaceScratch" "$deniedScratch"' EXIT

install -o t3code -g t3code -m 0600 /dev/null "$sentinel"
printf 'synthetic-only' > "$sentinel"

pid=$(systemctl show -p MainPID --value t3code)
test "$pid" -gt 0
uid=$(id -u t3code)
gid=$(id -g t3code)

# shellcheck disable=SC2016 # Variables expand inside the service namespace shell.
nsenter --target "$pid" --mount --setuid "$uid" --setgid "$gid" -- \
  /run/current-system/sw/bin/bash -c '
    set -euo pipefail
    sentinel=$1
    scratch=$2
    workspaceScratch=$3
    deniedScratch=$4
    test "$(cat "$sentinel")" = synthetic-only
    printf allowed > "$scratch"
    printf allowed > "$workspaceScratch"
    if cat "/persist$sentinel" >/dev/null 2>&1; then
      echo "raw persistence path was readable" >&2
      exit 1
    fi
    if cat "/proc/1/root/persist$sentinel" >/dev/null 2>&1; then
      echo "PID 1 root bypassed the persistence mask" >&2
      exit 1
    fi
    if nsenter --target 1 --mount -- true >/dev/null 2>&1; then
      echo "service UID entered PID 1 mount namespace" >&2
      exit 1
    fi
    if cat /var/lib/tailscale/tailscaled.state >/dev/null 2>&1; then
      echo "Tailscale identity was readable" >&2
      exit 1
    fi
    if test -e /run/tailscale/tailscaled.sock; then
      echo "Tailscale socket was visible" >&2
      exit 1
    fi
    if test -e /dev/incus/sock; then
      echo "Incus guest metadata socket was visible" >&2
      exit 1
    fi
    if touch "$deniedScratch" 2>/dev/null; then
      echo "undeclared T3 write succeeded" >&2
      exit 1
    fi
    if touch "/persist$scratch" 2>/dev/null; then
      echo "raw persistence write succeeded" >&2
      exit 1
    fi
    echo "declared state and workspace writable; backing path and Tailscale state denied"
  ' _ "$sentinel" "$scratch" "$workspaceScratch" "$deniedScratch"
