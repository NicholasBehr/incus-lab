{ role, account }:
{ pkgs, ... }:
let
  events = pkgs.callPackage ../../packages/jellyfin-events/package.nix { };
  command = "${events}/bin/jellyfin-events";
  port = (import ../../lib/jellyfin-events.nix).${role}.port;
  dir = "/persist/${role}";
  online = "/sys/class/net/e*";
  service = {
    Type = "oneshot";
    User = account;
    Group = account;
    WorkingDirectory = dir;
    UMask = "0077";
    NoNewPrivileges = true;
    Restart = "on-failure";
    RestartSec = "1min";
  };
in
{
  # Stable across root replacement, including when a manager tests its script.
  environment.systemPackages = [
    (pkgs.writeShellScriptBin "jellyfin-notify" ''
      exec ${command} notify ${role}
    '')
  ];
  services.incusGuestPersistence.guardedServices = [
    "jellyfin-connect"
    "jellyfin-notify"
  ];
  # Reconcile both existing deployments and the first successful media enrollment.
  systemd.paths.jellyfin-connect = {
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExistsGlob = online;
    pathConfig.PathChanged = "${dir}/connections.json";
  };
  systemd.services.jellyfin-connect = {
    wantedBy = [ "multi-user.target" ];
    requires = [ "${role}.service" ];
    after = [ "${role}.service" ];
    unitConfig = {
      ConditionPathExistsGlob = online;
      ConditionPathExists = "${dir}/connections.json";
    };
    path = [ pkgs.curl ];
    serviceConfig = service // {
      ExecStart = "${command} configure ${role} /run/current-system/sw/bin/jellyfin-notify";
    };
  };
  systemd.paths.jellyfin-notify = {
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExistsGlob = online;
    pathConfig.PathExists = [
      "${dir}/.jellyfin-pending"
      "${dir}/.jellyfin-sending"
    ];
  };
  systemd.services.jellyfin-notify = {
    after = [ "service-tailscale-activate.service" ];
    unitConfig.ConditionPathExistsGlob = online;
    serviceConfig = service // {
      ExecStart = "${command} send ${toString port}";
    };
  };
}
