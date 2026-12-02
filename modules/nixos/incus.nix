# Run the Incus daemon with AppArmor confinement and persistent state.
{ lib, pkgs, ... }:
{
  virtualisation.incus = {
    enable = true;
    # Standalone live certificate replacement requires a recent Incus CLI/server.
    package = pkgs.incus;
    ui.enable = true;
  };

  security.apparmor.enable = true;

  # The upstream Incus AppArmor policy includes this directory during early
  # boot, before a fresh Incus daemon has created its persistent state.
  systemd.services = {
    apparmor.serviceConfig.ExecStartPre = lib.mkBefore [
      "${pkgs.coreutils}/bin/install -d -m 0700 /var/lib/incus/security/apparmor/profiles"
    ];
    incus = {
      requires = [ "apparmor.service" ];
      after = [ "apparmor.service" ];
    };
  };
  environment.persistence."/persist".directories = [ "/var/lib/incus" ];
}
