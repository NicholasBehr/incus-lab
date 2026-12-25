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
  load =
    names:
    if managed then
      [ "client:${cfg.credentialDirectory}" ]
    else
      map (file: "${file}:${cfg.credentialDirectory}/${file}") names;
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
  # Run all Kafka I/O and checkpoint handling unprivileged. A successful
  # read can request only the fixed, independently verified catalog scan.
  listen = pkgs.writeShellScript "listen-releases" ''
    set -euo pipefail
    user=(${pkgs.util-linux}/bin/setpriv --reuid=incus-events --regid=incus-events --clear-groups --no-new-privs)
    "''${user[@]}" ${bin} _release-wait
    # A timer may already be reconciling an older snapshot of main.
    while [[ "$(${pkgs.systemd}/bin/systemctl show guest-image-sync.service -p ActiveState --value)" == activating ]]; do
      ${pkgs.coreutils}/bin/sleep 2
    done
    ${pkgs.systemd}/bin/systemctl start guest-image-sync.service
    "''${user[@]}" ${pkgs.coreutils}/bin/mv -fT "$STATE_DIRECTORY/release-pending" "$STATE_DIRECTORY/release-offset"
    "''${user[@]}" ${pkgs.coreutils}/bin/sync "$STATE_DIRECTORY"
  '';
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
  imports = [ ./service-enrollment.nix ];
  options.services.incusEvents = {
    enable = lib.mkEnableOption "periodic Incus state publication to Kafka";
    releaseListener = lib.mkOption {
      type = lib.types.bool;
      default = config.services.serviceDeployment.sync or false;
      description = "Wake the verified GitHub release scanner on Kafka notifications.";
    };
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
      repository =
        if cfg.releaseListener && cfg.testCAFile == null then
          config.services.serviceDeployment.repository
        else
          "NicholasBehr/incus-lab";
      inherit (cfg) broker testCAFile;
      requiredFiles = lib.optionals managed requiredFiles;
    };
    services.serviceEnrollment.providers.kafka = lib.mkIf managed {
      binary = pkgs.writeShellScript "enroll-publisher" ''
        set -eu
        export PATH=/run/current-system/sw/bin
        case "$1" in
          status) test -s ${cfg.credentialDirectory}/password && exec events doctor ;;
          enroll) exec backup _enroll-publisher ;;
        esac
      '';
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
      // lib.optionalAttrs (managed && cfg.releaseListener) {
        incus-release-listener = {
          description = "Reconcile verified releases on a GitHub Kafka notification";
          wantedBy = [ "incus-events.target" ];
          partOf = [ "incus-events.target" ];
          unitConfig = gate;
          serviceConfig = {
            Type = "simple";
            User = "incus-events";
            LoadCredential = load files;
            StateDirectory = "incus-event-keys";
            StateDirectoryMode = "0700";
            ExecStart = "+${listen}";
            Restart = "always";
            RestartSec = if cfg.testCAFile == null then "60s" else "5s";
            UMask = "0077";
          };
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
