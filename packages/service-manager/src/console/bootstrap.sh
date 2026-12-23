#!/bin/bash
set -euo pipefail
umask 077
. /etc/os-release
[[ $ID == debian && $(uname -m) == x86_64 ]]
[[ $(cat /proc/sys/kernel/kexec_load_disabled) == 0 ]]
root=$(findmnt -no UUID -M /)
[[ $root =~ ^[0-9a-f-]{36}$ ]]
systemctl disable --now ssh.service ssh.socket || true
work=$(mktemp -d /var/tmp/cloud-install.XXXXXXXX)
cd "$work"
trap 'rm -rf -- "$work"' EXIT
curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --max-filesize @bytes@ \
  https://github.com/NicholasBehr/incus-lab/releases/download/cloud-@revision@/installer.tar -o installer.tar
[[ $(stat -c %s installer.tar) == @bytes@ ]]
echo '@sha256@  installer.tar' | sha256sum -c -
tar -xf installer.tar bzImage initrd.gz cmdline
kexec --load ./bzImage --initrd=./initrd.gz --command-line="$(cat cmdline) bootstrap.root=$root"
sync
systemctl kexec
