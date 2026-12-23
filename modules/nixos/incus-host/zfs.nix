# Import and scrub host pools, then reset the disposable root during early boot.
{ config, ... }:
{
  boot = {
    zfs = {
      devNodes = "/dev/disk/by-id";
      extraPools = builtins.filter (name: name != "fast") config.lab.incusHost.pools;
      forceImportRoot = false;
      forceImportAll = false;
    };

    initrd.systemd.services.reset-root = {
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
  };

  services.zfs.autoScrub.enable = true;
}
