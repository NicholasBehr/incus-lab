# HDD spindown

The three `bulk` HDDs in `hosts/incus-lab/disk-inventory.nix` receive an ATA
standby timeout of 15 minutes (`hdparm -S 180`). A udev rule matches each drive
by serial number and applies the timer when the disk appears, including after a
reboot or reattachment. The NVMe disks are not matched. A disk only enters
standby if I/O remains idle for the full interval; activity from ZFS, Incus
guests, or monitoring restarts the timer.

On the physical host, all three `ID_SERIAL` values were confirmed against the
inventory. After manually setting `hdparm -S 180`, all three drives reported
`standby` with `hdparm -C`. The udev rule still needs verification after the
updated NixOS generation boots.

After staging and booting a reviewed host update, run this on the physical host:

```sh
for disk in /dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM0ZXRPT \
            /dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM1879GT \
            /dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM18T80T; do
  test -e "$disk" || { echo "Missing $disk"; continue; }
  udevadm info --query=property --name="$disk" | grep '^ID_SERIAL='
  sudo hdparm -C "$disk"
done
```

Leave `bulk` and its guests idle for at least 15 minutes, then run the same
`hdparm -C` loop again. `standby` for all three disks confirms spindown. A
`zpool status`, file read, SMART scan, or other disk access during the wait can
reset the timer or wake the disks. If a disk remains `active/idle`, inspect
the workload's I/O before changing the timeout.
