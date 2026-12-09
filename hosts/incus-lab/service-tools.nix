{ config, pkgs, ... }:
{
  environment.systemPackages = [
    pkgs.borgbackup
    pkgs.openssh
  ];
  imports = [
    ../../modules/nixos/service-enrollment.nix
    ../../modules/nixos/service-deployment.nix
  ];
  services.serviceEnrollment = {
    enable = true;
    instanceType = "host";
    service = config.networking.hostName;
    credentials = {
      borg = {
        kind = "borg";
        binary = "${pkgs.openssh}/bin/ssh-keygen";
        home = "/root";
        stateDir = "/var/lib/incus-backup-credentials";
      };
      github = {
        kind = "github";
        binary = "${pkgs.gh}/bin/gh";
        user = "admin";
        home = "/home/admin";
        stateDir = "/home/admin/.config/gh";
        gitCredentialHelper = true;
      };
      tailscale = {
        kind = "tailscale";
        binary = "${pkgs.tailscale}/bin/tailscale";
        home = "/var/lib/tailscale";
        stateDir = "/var/lib/tailscale";
        hostname = config.networking.hostName;
        tag = "tag:incus-host";
        tailscaleSSH = true;
        netfilterMode = "off";
      };
    };
  };
  systemd.tmpfiles.rules = [
    "d /home/admin/.config 0700 admin users -"
    "d /home/admin/.config/gh 0700 admin users -"
  ];
  services.serviceDeployment = {
    enable = true;
    checkout = "/home/admin/incus-lab";
    fetchUser = "admin";
    # Repository identity is explicit; working-directory remotes are not trusted.
    repository = "NicholasBehr/incus-lab";
  };
}
