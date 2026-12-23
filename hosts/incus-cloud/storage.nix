{
  disko.devices = {
    disk.system = {
      type = "disk";
      device = "/dev/sda";
      content = {
        type = "gpt";
        partitions = {
          bios = {
            priority = 1;
            size = "1M";
            type = "EF02";
          };
          ESP = {
            priority = 2;
            size = "2G";
            type = "EF00";
            content = {
              type = "filesystem";
              format = "vfat";
              mountpoint = "/boot";
              mountOptions = [ "umask=0077" ];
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
    };
    zpool.fast = (import ../../modules/nixos/incus-host/pool.nix) // {
      datasets = import ../../modules/nixos/incus-host/datasets.nix;
    };
  };
}
