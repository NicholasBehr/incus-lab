# Paths are the serials of the seven task-owned Incus volumes. Never use this
# configuration on the physical host: Disko destroys every listed disk.
{
  imports = [
    (import ../modules/nixos/storage/zfs-layout.nix {
      nvmeIds = map (n: "/dev/disk/by-id/scsi-0QEMU_QEMU_HARDDISK_incus_disk${toString n}") [
        1
        2
        3
        4
      ];
      hddIds = map (n: "/dev/disk/by-id/scsi-0QEMU_QEMU_HARDDISK_incus_disk${toString n}") [
        5
        6
        7
      ];
      espSize = "256M";
    })
  ];
  networking.hostId = "a16c5290";
  boot.supportedFilesystems = [ "zfs" ];
  system.stateVersion = "26.05";
}
