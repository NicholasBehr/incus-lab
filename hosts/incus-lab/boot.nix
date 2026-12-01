{ config, lib, ... }:
{
  boot = {
    initrd.systemd.enable = true;
    loader = {
      systemd-boot.enable = lib.mkForce false;
      efi.canTouchEfiVariables = false;
      grub = {
        enable = true;
        efiSupport = true;
        efiInstallAsRemovable = true;
        device = lib.mkForce "";
        copyKernels = true;
        configurationLimit = 5;
        mirroredBoots =
          map
            (path: {
              inherit path;
              devices = [ "nodev" ];
            })
            [
              "/boot"
              "/boot1"
              "/boot2"
              "/boot3"
            ];
      };
    };
    zfs = {
      devNodes = "/dev/disk/by-id";
      extraPools = [ "bulk" ];
      forceImportRoot = false;
      forceImportAll = false;
    };
  };

  services.zfs.autoScrub.enable = true;

  boot.initrd.systemd.services.reset-root = {
    description = "Reset the disposable root dataset";
    requires = [ "zfs-import-fast.service" ];
    after = [ "zfs-import-fast.service" ];
    requiredBy = [ "sysroot.mount" ];
    before = [ "sysroot.mount" ];
    unitConfig.DefaultDependencies = false;
    serviceConfig.Type = "oneshot";
    # Fail closed if the pristine snapshot is missing. Never recurse into
    # persistent or Incus datasets, and never destroy dependent clones.
    script = ''
      ${config.boot.zfs.package}/bin/zfs rollback fast/host/root@blank
    '';
  };
}
