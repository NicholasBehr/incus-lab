#!/usr/bin/env bash
# Run only in a Nix build sandbox. Replace every external side effect with a
# local function. Exercise the actual control flow with errexit enabled.
set -euo pipefail
workdir=$PWD
mkdir run
# shellcheck disable=SC2016
sed -e 's|^\. /etc/os-release|ID=debian|' \
    -e 's|$(cat /proc/sys/kernel/kexec_load_disabled)|0|' \
    -e 's|/var/tmp/|./|' -e 's/@bytes@/4/g' \
    -e "s/@sha256@/$(printf good | sha256sum | cut -d' ' -f1)/g" "$1" >bootstrap
sed -e "s|/run/|$workdir/run/|g" -e '/^export PATH=/d' \
    -e 's|/proc/meminfo|memory|' "$2" >wizard
findmnt() { echo a41de13f-3fc1-4ae1-9067-52b8aa341438; }
systemctl() { echo "$1" >>"$workdir/actions"; }
curl() {
  case "$scenario" in
    offline) return 7 ;;
    corrupt) printf oops >installer.tar ;;
    truncated) printf bad >installer.tar ;;
    intact) printf good >installer.tar ;;
  esac
}
tar() { echo extract >>"$workdir/actions"; echo test >cmdline; }
kexec() { echo load >>"$workdir/actions"; }
sync() { :; }
udevadm() { :; }
lsblk() { :; }
zpool() { :; }
nproc() { echo "${cpus:-2}"; }
python3() { :; }
nix-store() { :; }
# shellcheck disable=SC2016
mkpasswd() { cat >/dev/null; echo '$y$fixture'; }
interrupt() { echo partition >>actions; return 77; }
export -f findmnt systemctl curl tar kexec sync udevadm lsblk zpool nproc python3 nix-store mkpasswd interrupt
export workdir revision=fixture target=fixture partition=interrupt guard=fixture
for scenario in offline corrupt truncated intact; do
  : >actions
  rc=0
  scenario=$scenario bash bootstrap || rc=$?
  if [[ $scenario == intact ]]; then
    [[ $rc == 0 && $(cat actions) == $'disable\nextract\nload\nkexec' ]]
  else
    [[ $rc != 0 && $(cat actions) == disable ]]
  fi
done
: >actions
confirm='ERASE incus-cloud /dev/sda'
for choice in cpu ram cancel mismatch interrupted replay; do
  export cpus=2
  echo "MemTotal: 3700000 kB" >memory
  reply=$confirm
  repeat=example-password
  case "$choice" in
    cpu) cpus=1 ;;
    ram) echo "MemTotal: 3699999 kB" >memory ;;
    cancel) reply=cancel ;;
    mismatch) repeat=wrong ;;
  esac
  rc=0
  bash wizard >log 2>&1 <<<"none
$reply
example-password
$repeat" || rc=$?
  [[ $rc != 0 ]]
  ! grep -q example-password log || exit 1
  case "$choice" in
    cpu|ram|cancel|mismatch) [[ ! -s actions && ! -f run/partitioning-started ]] ;;
    interrupted) [[ $rc == 77 && -f run/partitioning-started && $(cat actions) == partition ]] ;;
    replay) [[ $rc == 1 && $(cat actions) == partition ]] ;;
  esac
done
