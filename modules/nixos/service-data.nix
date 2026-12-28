# Publish the existing, backup-covered secondary filesystem at /data.
# Keep the Incus role, marker and Borg archive key stable across root rollback.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  persistence = config.services.incusGuestPersistence;
in
{
  assertions = [
    {
      assertion = persistence.enable && persistence.secondary;
      message = "Service data requires a guarded secondary volume";
    }
  ];
  systemd.mounts = [
    {
      what = "/persist-data";
      where = "/data";
      type = "none";
      options = "bind";
      unitConfig.ConditionPathIsMountPoint = "/persist-data";
    }
  ];
  systemd.services = lib.genAttrs persistence.guardedServices (_: {
    requires = [ "data.mount" ];
    after = [ "data.mount" ];
    serviceConfig.ExecStartPre = lib.mkBefore [
      "+${pkgs.coreutils}/bin/test /data -ef /persist-data"
    ];
  });
}
