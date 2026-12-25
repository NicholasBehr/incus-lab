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
  managed = cfg.broker == null;
  load = map (file: "${file}:${cfg.credentialDirectory}/${file}");
  files = [
    "username"
    "password"
  ]
  ++ lib.optional managed "hostname";
  requiredFiles = map (file: "${cfg.credentialDirectory}/${file}") files;
  gate = lib.optionalAttrs managed {
    RequiresMountsFor = [ cfg.credentialDirectory ];
    ConditionFileNotEmpty = requiredFiles;
  };
  timer = interval: {
    wantedBy = [ (if managed then "incus-events.target" else "timers.target") ];
    partOf = lib.optional managed "incus-events.target";
    unitConfig = gate;
    timerConfig = {
      OnUnitActiveSec = "${toString interval}s";
      RandomizedDelaySec = "2s";
      AccuracySec = "1s";
    }
    // (if managed then { OnActiveSec = "20s"; } else { OnBootSec = "20s"; });
  };
  track =
    name:
    builtins.elem name [
      "health"
      "backup"
      "deployment"
    ];
  # Only the sampler needs host privileges. No samples are spooled to disk.
  run =
    name:
    pkgs.writeShellScript "observe-${name}" ''
      set -eo pipefail
      ${bin} ${
        if track name then "_sample" else "sample"
      } ${name} | ${pkgs.util-linux}/bin/setpriv --reuid=incus-events --regid=incus-events --clear-groups --no-new-privs ${bin} _send ${name}
    '';
in
{
  options.services.incusEvents = {
    enable = lib.mkEnableOption "periodic Incus state publication to Kafka";
    broker = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "[a-zA-Z0-9.-]+:[0-9]+");
      default = null;
      description = "Static TLS bootstrap endpoint, or null to wait for Kafka enrollment on the tailnet.";
    };
    testCAFile = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "/.*");
      default = null;
      description = "Synthetic TLS trust bundle for the disposable backup lab only.";
    };
    credentialDirectory = lib.mkOption {
      type = lib.types.strMatching "/.*";
      default = "/persist/etc/incus-events";
      description = "Root-only directory containing the SCRAM username and password. Managed enrollment adds hostname.";
    };
  };
  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.testCAFile == null || config.networking.hostName == "backup-guests-lab";
        message = "Synthetic Kafka credentials are restricted to the backup lab.";
      }
    ];
    users.groups.incus-events = { };
    users.users.incus-events = {
      isSystemUser = true;
      group = "incus-events";
    };
    systemd.targets.incus-events = lib.mkIf managed {
      description = "Publish Incus observations after Kafka enrollment";
      wantedBy = [ "multi-user.target" ];
      unitConfig = gate;
    };
    environment.etc."incus-events.json".text = builtins.toJSON {
      host = config.networking.hostName;
      inherit (cfg) broker testCAFile;
      requiredFiles = lib.optionals managed requiredFiles;
    };
    environment.systemPackages = [ package ];
    systemd.services =
      (units (
        name: _: {
          unitConfig = gate;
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
            LoadCredential = load files;
            ExecStart = "+${run name}";
            TimeoutStartSec = if name == "health" then 100 else 45;
          }
          // lib.optionalAttrs (track name) {
            StateDirectory = "incus-event-keys";
            StateDirectoryMode = "0700";
          };
        }
      ))
      // {
        incus-events-doctor.unitConfig = gate;
        incus-events-doctor.serviceConfig = {
          Type = "oneshot";
          User = "incus-events";
          LoadCredential = load files;
          ExecStart = "${bin} _doctor";
        };
      }
      // lib.optionalAttrs managed {
        incus-events-rotate = {
          description = "Rotate the enrolled Kafka publisher credential when due";
          unitConfig = {
            RequiresMountsFor = [ cfg.credentialDirectory ];
            ConditionPathExists = "${cfg.credentialDirectory}/password";
          };
          path = [
            pkgs.coreutils
            config.virtualisation.incus.package
            "/run/current-system/sw"
          ];
          serviceConfig = {
            Type = "oneshot";
            UMask = "0077";
            ExecStart = "/run/current-system/sw/bin/backup _rotate-kafka";
          };
        };
      };
    systemd.timers =
      units (_: timer)
      // lib.optionalAttrs managed {
        incus-events-rotate = {
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = "*-*-* 11:00:00";
            RandomizedDelaySec = "30m";
            Persistent = true;
          };
        };
      };
  };
}
