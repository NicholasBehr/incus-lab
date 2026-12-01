{ lib, ... }:
let
  nvmeIds = [
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2339E8794C2C"
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2414E8A3D454"
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2414E8A450A5"
    "/dev/disk/by-id/nvme-CT2000P3PSSD8_2436E98ABA2F"
  ];
  hddIds = [
    "/dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM0ZXRPT"
    "/dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM1879GT"
    "/dev/disk/by-id/ata-WDC_WD8005FFBX-68CAKN0_WD-AM18T80T"
  ];
  poolDefaults = {
    type = "zpool";
    options.ashift = "12";
    rootFsOptions = {
      mountpoint = "none";
      compression = "zstd";
      atime = "off";
      xattr = "sa";
      acltype = "posixacl";
    };
  };
in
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
                size = "2G";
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
        datasets = {
          host = {
            type = "zfs_fs";
            options.mountpoint = "none";
          };
          "host/root" = {
            type = "zfs_fs";
            mountpoint = "/";
            options.mountpoint = "legacy";
            # Taken before installation; reset only this dataset on boot.
            postCreateHook = "zfs snapshot fast/host/root@blank";
          };
          "host/nix" = {
            type = "zfs_fs";
            mountpoint = "/nix";
            options.mountpoint = "legacy";
          };
          "host/persist" = {
            type = "zfs_fs";
            mountpoint = "/persist";
            options.mountpoint = "legacy";
          };
          incus = {
            type = "zfs_fs";
            options.mountpoint = "none";
          };
        };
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
