{ pkgs, ... }:
{
  virtualisation.incus = {
    enable = true;
    # Standalone live certificate replacement requires a recent Incus CLI/server.
    package = pkgs.incus;
    ui.enable = true;
  };

  security.apparmor.enable = true;
  environment.persistence."/persist".directories = [ "/var/lib/incus" ];
}
