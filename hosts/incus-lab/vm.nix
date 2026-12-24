# VM hardware and identity overrides for the shared host configuration.
{ lib, ... }:
let
  disk = n: "/dev/disk/by-id/scsi-0QEMU_QEMU_HARDDISK_incus_disk${toString n}";
  fast = lib.genAttrs (map (n: "nvme${toString n}") (lib.range 0 3)) (
    name:
    let
      index = lib.toInt (lib.removePrefix "nvme" name);
    in
    {
      device = lib.mkForce (disk (index + 1));
      content.partitions.ESP.size = lib.mkForce "256M";
    }
  );
  bulk = lib.genAttrs (map (n: "hdd${toString n}") (lib.range 0 2)) (
    name:
    let
      index = lib.toInt (lib.removePrefix "hdd" name);
    in
    {
      device = lib.mkForce (disk (index + 5));
    }
  );
in
{
  disko.devices.disk = fast // bulk;
  networking = {
    hostName = lib.mkForce "incus-lab-vm";
    hostId = lib.mkForce "a16c5290";
  };
  # A workshop VM has synthetic persistence and must never contact the
  # operator's off-host backup repository.
  services.serviceDeployment.sync = lib.mkForce false;
  services.incusBackup.enable = lib.mkForce false;
  lab.incusHost.scheduled = lib.mkForce false;
  boot = {
    initrd.availableKernelModules = [
      "virtio_pci"
      "virtio_scsi"
      "virtio_blk"
    ];
    loader = {
      grub.enable = lib.mkForce false;
    };
  };
  virtualisation.incus.agent.enable = true;
}
