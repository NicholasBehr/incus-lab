# shellcheck disable=SC2154,SC2016
set -euo pipefail
umask 077
export PATH=/run/current-system/sw/bin:$PATH
trap 'echo "Installation stopped. Inspect the console. Never retry partitioning on a partial install."' ERR

echo "incus-cloud • offline NixOS installation • $revision"
echo "Target $target"
udevadm settle
lsblk -o NAME,SIZE,TYPE,MODEL,SERIAL,FSTYPE
python3 "$guard" disk
test "$(uname -m)" = x86_64
test "$(nproc)" -ge 4
test "$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)" -ge "$minimumKiB"
test -z "$(zpool list -H -o name)"
test ! -e /run/partitioning-started
test ! -e /mnt/etc/NIXOS
echo "Checking the complete offline closure before erasing the disk"
nix-store --query --requisites "$target" "$partition" | xargs -r nix-store --verify-path
read -r -p "Assigned IPv6 address with /64 or none for IPv4 only > " address
python3 "$guard" network "$address" >/run/provider.conf
echo "ALL DATA ON /dev/sda WILL BE DESTROYED. Only proceed on a fresh Debian server."
read -r -p "Type ERASE incus-cloud /dev/sda to install > " reply
[[ $reply == 'ERASE incus-cloud /dev/sda' ]] || exit 1
read -r -s -p "New admin password (12+ characters) > " first
echo
read -r -s -p "Repeat password > " second
echo
[[ $first == "$second" && ${#first} -ge 12 && ${#first} -le 128 ]]
printf '%s\n' "$first" | mkpasswd --method=yescrypt --stdin >/run/admin-hash
unset first second
grep -q '^\$y\$' /run/admin-hash
udevadm settle
python3 "$guard" disk
touch /run/partitioning-started
"$partition"
for mount in /mnt /mnt/boot /mnt/persist /mnt/nix; do mountpoint -q "$mount"; done
zfs list -H fast/host/root@blank
install -Dm600 /run/admin-hash /mnt/persist/secrets/admin-password
install -Dm644 /run/provider.conf /mnt/persist/network/provider.conf
nixos-install --system "$target" --no-root-password --no-channel-copy --substituters ""
test -s /mnt/persist/secrets/admin-password
test -s /mnt/boot/grub/grub.cfg
test -s /mnt/boot/EFI/BOOT/BOOTX64.EFI || test -s /mnt/boot/EFI/boot/bootx64.efi
echo "Installation complete. Sign in locally as admin and run sudo enroll-service enroll tailscale."
cd /
sync
umount -R /mnt
zpool export fast
systemctl reboot
