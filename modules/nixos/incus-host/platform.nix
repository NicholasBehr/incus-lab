{ config, pkgs, ... }:
{
  # Record compatibility in each generation, including offline rollback targets.
  environment.etc."incus-platform.json".text = builtins.toJSON {
    protocol = 1;
    host = config.networking.hostName;
    incus = toString config.virtualisation.incus.package;
    zfs = toString config.boot.zfs.package;
    stateVersion = config.system.stateVersion;
    secureBoot = config.boot.lanzaboote.enable or false;
    revision = config.system.configurationRevision;
  };
  environment.systemPackages = [ pkgs.util-linux ];
}
