{ lib, pkgs, ... }:
let
  # Match the same physical disks used by Disko, independent of /dev/sdX order.
  hddIds = (import ./disk-inventory.nix).hddIds;
  serials = map (id: lib.removePrefix "/dev/disk/by-id/ata-" id) hddIds;
in
{
  environment.systemPackages = [ pkgs.hdparm ];

  assertions = [
    {
      assertion = builtins.all (lib.hasPrefix "/dev/disk/by-id/ata-") hddIds;
      message = "HDD spindown requires ATA by-id paths in disk-inventory.nix";
    }
  ];

  # ATA standby timer value 180 is 15 minutes (180 * 5 seconds).
  services.udev.extraRules = lib.concatMapStringsSep "\n" (
    serial:
    ''ACTION=="add", SUBSYSTEM=="block", ENV{DEVTYPE}=="disk", ENV{ID_SERIAL}=="${serial}", RUN+="${pkgs.hdparm}/bin/hdparm -S 180 /dev/%k"''
  ) serials;
}
