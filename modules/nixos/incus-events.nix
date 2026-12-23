{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.incusEvents;
  package = pkgs.callPackage ../../packages/event-publisher/package.nix { };
  bin = "${package}/bin/events";
  topics = {
    health = 30;
    resources = 60;
    storage = 60;
    operations = 10;
    inventory = 60;
    deployment = 60;
    backup = 60;
  };
  units =
    f:
    lib.mapAttrs' (name: interval: lib.nameValuePair "incus-events-${name}" (f name interval)) topics;
  credentials = map (file: "${file}:${cfg.credentialDirectory}/${file}") [
    "ca.pem"
    "client.pem"
    "client.key"
  ];
  # Only the sampler needs host privileges. No intermediate files or retries.
  run =
    name:
    pkgs.writeShellScript "observe-${name}" ''
      set -eo pipefail
      ${bin} sample ${name} | ${pkgs.util-linux}/bin/setpriv --reuid=incus-events --regid=incus-events --clear-groups --no-new-privs ${bin} _send ${name}
    '';
in
{
  options.services.incusEvents = {
    enable = lib.mkEnableOption "periodic Incus state publication to Kafka";
    broker = lib.mkOption {
      type = lib.types.strMatching "[a-zA-Z0-9.-]+:[0-9]+";
      description = "TLS bootstrap endpoint on the tailnet.";
    };
    credentialDirectory = lib.mkOption {
      type = lib.types.strMatching "/.*";
      default = "/persist/etc/incus-events";
      description = "Root-only directory containing ca.pem, client.pem and client.key.";
    };
  };
  config = lib.mkIf cfg.enable {
    users.groups.incus-events = { };
    users.users.incus-events = {
      isSystemUser = true;
      group = "incus-events";
    };
    environment.etc."incus-events.json".text = builtins.toJSON {
      host = config.networking.hostName;
      inherit (cfg) broker;
    };
    environment.systemPackages = [ package ];
    systemd.services =
      (units (
        name: _: {
          environment.LC_ALL = "C";
          path = [
            pkgs.coreutils
            pkgs.systemd
            config.virtualisation.incus.package
            config.boot.zfs.package
            "/run/current-system/sw"
          ];
          serviceConfig = {
            Type = "oneshot";
            User = "incus-events";
            LoadCredential = credentials;
            ExecStart = "+${run name}";
            TimeoutStartSec = if name == "health" then 100 else 45;
          };
        }
      ))
      // {
        incus-events-doctor.serviceConfig = {
          Type = "oneshot";
          User = "incus-events";
          LoadCredential = credentials;
          ExecStart = "${bin} _doctor";
        };
      };
    systemd.timers = units (
      _: interval: {
        wantedBy = [ "timers.target" ];
        timerConfig = {
          OnBootSec = "20s";
          OnUnitActiveSec = "${toString interval}s";
          RandomizedDelaySec = "2s";
          AccuracySec = "1s";
        };
      }
    );
  };
}
