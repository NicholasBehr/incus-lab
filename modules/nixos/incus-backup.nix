{ config, lib, ... }:
let
  cfg = config.services.incusBackup;
  inherit (lib)
    mkEnableOption
    mkIf
    mkOption
    types
    ;
in
{
  options.services.incusBackup = {
    enable = mkEnableOption "scheduled production service backups";
    package = mkOption {
      type = types.nullOr types.package;
      default = null;
      description = "Completed backup runner package with an incus-backup run command.";
    };
    schedule = mkOption {
      type = types.str;
      default = "*-*-* 02:00:00";
      description = "Systemd OnCalendar expression in the host's timezone.";
    };
  };

  config = mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.package != null;
        message = "incusBackup requires a completed runner package; the current planner is read-only";
      }
    ];
    systemd.services.incus-backup = {
      description = "Back up production Incus service persistence";
      requires = [ "incus.service" ];
      after = [
        "incus.service"
        "network-online.target"
      ];
      wants = [ "network-online.target" ];
      unitConfig.RequiresMountsFor = [
        "/persist"
        "/var/lib/incus"
      ];
      serviceConfig = {
        Type = "oneshot";
        User = "root";
        ExecStart = if cfg.package == null then "/bin/false" else "${cfg.package}/bin/incus-backup run";
        StateDirectory = "incus-backup";
        StateDirectoryMode = "0700";
        RuntimeDirectory = "incus-backup";
        RuntimeDirectoryMode = "0700";
        UMask = "0077";
      };
    };
    systemd.timers.incus-backup = {
      description = "Daily production Incus service backup schedule";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = cfg.schedule;
        Persistent = true;
        AccuracySec = "1min";
        Unit = "incus-backup.service";
      };
    };
  };
}
