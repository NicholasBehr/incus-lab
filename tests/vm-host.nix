{ lib, pkgs, ... }:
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
  imports = [ ../hosts/incus-lab ];
  disko.devices.disk = fast // bulk;
  networking = {
    hostName = lib.mkForce "incus-lab-test";
    hostId = lib.mkForce "a16c5290";
  };
  boot = {
    initrd.availableKernelModules = [
      "virtio_pci"
      "virtio_scsi"
      "virtio_blk"
    ];
    loader = {
      grub.enable = lib.mkForce false;
      external = {
        enable = true;
        installHook = pkgs.writeShellScript "vm-test-bootloader" "true";
      };
    };
  };
  virtualisation.incus.agent.enable = true;
}
