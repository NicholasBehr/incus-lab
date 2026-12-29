# Invoked only by Incus exec during setup. No SSH listener or login shell.
{ role, account }:
{ pkgs, lib, ... }:
let
  tools = pkgs.callPackage ../../packages/media-library/package.nix { };
  cli = "${tools}/bin/media-library";
  manager = builtins.elem role [
    "prowlarr"
    "radarr"
    "sonarr"
  ];
  managesProfiles = builtins.elem role [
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
    ++ lib.optionals (role == "media-library") [
      pkgs.rclone
      pkgs.openssh
    ]
  );
  receiver = pkgs.writeShellScriptBin "media-enrollment-receive" ''
    set -eu
    export PATH=${bin}
    mountpoint -q /persist
    systemctl is-active --quiet ${unit}
    /run/current-system/sw/bin/guest-state status >/dev/null
    /run/current-system/sw/bin/enroll-service status tailscale >/dev/null
    exec runuser -u ${account} -- ${cli} receive ${role}
  '';
in
{
  environment.systemPackages = [ receiver ];
  services.incusGuestPersistence.guardedServices =
    lib.optional manager "media-links" ++ lib.optional managesProfiles "media-profiles";
  # Recyclarr runs independently. Wait for both scored profiles before pruning.
  systemd.timers.media-profiles = lib.mkIf managesProfiles {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "5min";
      OnCalendar = "hourly";
    };
  };
  systemd.services.media-profiles = lib.mkIf managesProfiles {
    unitConfig.Requisite = "${role}.service";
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
      ExecStart = "${cli} prune-profiles ${role}";
      NoNewPrivileges = true;
    };
  };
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
