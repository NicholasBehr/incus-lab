{ modulesPath, pkgs, ... }:
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../modules/nixos/guest-persistence.nix
    ../modules/nixos/service-enrollment.nix
  ];
  boot.isContainer = true;
  networking.hostName = "";
  networking.firewall.enable = true;
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    secondary = true;
    guardedServices = [ "deployment-fixture" ];
  };
  services.serviceEnrollment = {
    enable = true;
    instanceType = "container";
  };
  systemd.services.deployment-fixture = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
  };
  environment.systemPackages = [ pkgs.sqlite ];
  system.stateVersion = "26.05";
}
