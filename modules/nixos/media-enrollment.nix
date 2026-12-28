# Only a narrowly scoped Tailscale SSH login. The account cannot select a command.
{ role, account }:
{ pkgs, lib, ... }:
let
  tools = pkgs.callPackage ../../packages/media-sync/package.nix { };
  cli = "${tools}/bin/media-sync";
  manager = builtins.elem role [
    "prowlarr"
    "radarr"
    "sonarr"
  ];
  unit = if role == "recyclarr" then "recyclarr-state" else "media-state";
  bin = lib.makeBinPath (
    [
      pkgs.curl
      pkgs.coreutils
      pkgs.systemd
      pkgs.util-linux
    ]
    ++ lib.optionals (role == "media-sync") [
      pkgs.rclone
      pkgs.openssh
    ]
  );
  shell = pkgs.writeShellScriptBin "media-enrollment-shell" ''
    set -eu
    export PATH=${bin}
    mountpoint -q /persist
    systemctl is-active --quiet ${unit}
    exec ${cli} receive ${role}
  '';
in
{
  services.serviceTailscale.ssh = true;
  networking.firewall.interfaces.tailscale0.allowedTCPPorts = [ 22 ];
  environment.systemPackages = [ shell ];
  users.users.${account}.shell = "/run/current-system/sw/bin/media-enrollment-shell";
  services.incusGuestPersistence.guardedServices = lib.optional manager "media-links";
  systemd.paths.media-links = lib.mkIf manager {
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExistsGlob = "/sys/class/net/e*";
    pathConfig.PathChanged = "/persist/${role}/.links-retry";
  };
  systemd.services.media-links = lib.mkIf manager {
    wantedBy = [ "multi-user.target" ];
    requires = [ "${role}.service" ];
    after = [ "${role}.service" ];
    unitConfig = {
      ConditionPathExistsGlob = "/sys/class/net/e*";
      ConditionPathExists = "/persist/${role}/connections.json";
    };
    path = [ pkgs.curl ];
    serviceConfig = {
      Type = "oneshot";
      User = account;
      Group = account;
      UMask = "0077";
      ExecStart = "${cli} links ${role}";
      Restart = "on-failure";
      RestartSec = "2min";
      NoNewPrivileges = true;
    };
  };
}
