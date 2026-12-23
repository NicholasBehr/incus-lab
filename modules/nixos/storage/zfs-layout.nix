# Build the Disko ZFS layout from a supplied fast and bulk disk inventory.
{
  nvmeIds,
  hddIds,
  espSize ? "2G",
}:
{ lib, ... }:
let
  poolDefaults = import ../incus-host/pool.nix;
in
assert lib.assertMsg (builtins.length nvmeIds == 4) "ZFS layout requires four fast disk paths";
assert lib.assertMsg (builtins.length hddIds == 3) "ZFS layout requires three bulk disk paths";
assert lib.assertMsg (
  builtins.length (lib.unique (nvmeIds ++ hddIds)) == 7
) "ZFS disk paths must be unique";
assert lib.assertMsg (builtins.all (path: builtins.isString path && lib.hasPrefix "/dev/" path) (
  nvmeIds ++ hddIds
)) "ZFS disk paths must be absolute device paths";
{
  disko.devices = {
    disk = lib.listToAttrs (
      (lib.imap0 (
        index: device:
        lib.nameValuePair "nvme${toString index}" {
          type = "disk";
          inherit device;
          content = {
            type = "gpt";
            partitions = {
              ESP = {
                size = espSize;
                type = "EF00";
                content = {
                  type = "filesystem";
                  format = "vfat";
                  mountpoint = if index == 0 then "/boot" else "/boot${toString index}";
                  mountOptions = [
                    "umask=0077"
                    "nofail"
                    "x-systemd.device-timeout=5s"
                  ];
                };
              };
              zfs = {
                size = "100%";
                content = {
                  type = "zfs";
                  pool = "fast";
                };
              };
            };
          };
        }
      ) nvmeIds)
      ++ (lib.imap0 (
        index: device:
        lib.nameValuePair "hdd${toString index}" {
          type = "disk";
          inherit device;
          content = {
            type = "gpt";
            partitions.zfs = {
              size = "100%";
              content = {
                type = "zfs";
                pool = "bulk";
              };
            };
          };
        }
      ) hddIds)
    );
    zpool = {
      fast = poolDefaults // {
        options = poolDefaults.options // {
          autotrim = "on";
        };
        mode.topology = {
          type = "topology";
          vdev = [
            {
              mode = "mirror";
              members = [
                "nvme0"
                "nvme1"
              ];
            }
            {
              mode = "mirror";
              members = [
                "nvme2"
                "nvme3"
              ];
            }
          ];
        };
        datasets = import ../incus-host/datasets.nix;
      };
      bulk = poolDefaults // {
        mode = "raidz1";
        datasets.incus = {
          type = "zfs_fs";
          options.mountpoint = "none";
        };
      };
    };
  };
}
