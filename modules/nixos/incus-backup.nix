{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.incusBackup;
  inherit (lib)
    mkEnableOption
    mkIf
    mkOption
    types
    ;
  validCredential =
    value: value != null && lib.hasPrefix "/" value && !lib.hasPrefix "/nix/store/" value;
  borgPath = with pkgs; [
    borgbackup
    coreutils
    openssh
  ];
  borgEnvironment = {
    BORG_REPO = cfg.repository;
    BORG_PASSCOMMAND = "${pkgs.coreutils}/bin/cat %d/borg-passphrase";
    BORG_RSH = "${pkgs.openssh}/bin/ssh -i %d/ssh-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=%d/known-hosts -o PasswordAuthentication=no -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=3";
    BORG_BASE_DIR = "/var/cache/incus-backup/borg";
    # Network-dependent auto-detection can change when test wrappers or host
    # interfaces change, preventing Borg from recognizing its own stale locks.
    BORG_HOST_ID = "%H@%m";
    BORG_SECURITY_DIR = "/var/lib/incus-backup/borg-security";
  };
  borgCredentials = [
    "borg-passphrase:${toString cfg.passphraseFile}"
    "ssh-key:${toString cfg.sshKeyFile}"
    "known-hosts:${toString cfg.knownHostsFile}"
  ];
  backupService = {
    description = "Back up production Incus service persistence";
    path =
      with pkgs;
      [
        incus
        zfs
        util-linux
        hostname
      ]
      ++ borgPath;
    environment = borgEnvironment // {
      INCUS_BACKUP_MIN_FREE_BYTES = toString cfg.minimumFreeBytes;
    };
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
      LoadCredential = borgCredentials;
      StateDirectory = "incus-backup";
      StateDirectoryMode = "0700";
      CacheDirectory = "incus-backup";
      CacheDirectoryMode = "0700";
      RuntimeDirectory = "incus-backup";
      RuntimeDirectoryMode = "0700";
      UMask = "0077";
    };
  };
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
    minimumFreeBytes = mkOption {
      type = types.ints.positive;
      default = 268435456;
      description = "Minimum free bytes in each source pool before capture; a 10 percent reserve also applies.";
    };
    verificationSchedule = mkOption {
      type = types.str;
      default = "Sun *-*-* 03:00:00";
      description = "Systemd OnCalendar expression for full Borg data verification.";
    };
    maintenance = {
      enable = mkEnableOption "scheduled Borg pruning and compaction";
      sshKeyFile = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Separate host-local maintenance SSH key, never loaded by backup.";
      };
      schedule = mkOption {
        type = types.str;
        default = "Sun *-*-* 05:00:00";
        description = "Systemd calendar for per-service retention and compaction.";
      };
    };
    repository = mkOption {
      type = types.str;
      default = "";
      description = "SSH Borg repository URL, without credentials.";
    };
    passphraseFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Host-local Borg passphrase file, outside the Nix store.";
    };
    sshKeyFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Host-local SSH private key file, outside the Nix store.";
    };
    knownHostsFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Host-local pinned SSH known_hosts file, outside the Nix store.";
    };
  };

  config = mkIf cfg.enable {
    assertions = [
      {
        assertion =
          !cfg.maintenance.enable
          || (validCredential cfg.maintenance.sshKeyFile && cfg.maintenance.sshKeyFile != cfg.sshKeyFile);
        message = "incusBackup maintenance requires a separate host-local SSH key";
      }
      {
        assertion = cfg.package != null;
        message = "incusBackup requires a runner package";
      }
      {
        assertion = lib.hasPrefix "ssh://" cfg.repository;
        message = "incusBackup requires an ssh:// Borg repository URL";
      }
      {
        assertion = builtins.all validCredential [
          cfg.passphraseFile
          cfg.sshKeyFile
          cfg.knownHostsFile
        ];
        message = "incusBackup credentials must be absolute host paths outside /nix/store";
      }
    ];
    systemd = {
      services = {
        incus-backup-maintain = mkIf cfg.maintenance.enable {
          description = "Prune and compact production service backups";
          path = borgPath ++ [ pkgs.hostname ];
          environment = borgEnvironment;
          after = [ "network-online.target" ];
          wants = [ "network-online.target" ];
          unitConfig.RequiresMountsFor = [ "/persist" ];
          serviceConfig = {
            Type = "oneshot";
            User = "root";
            ExecStart =
              if cfg.package == null then
                [ "/bin/false" ]
              else
                [
                  "${cfg.package}/bin/incus-backup prune"
                  "${cfg.package}/bin/incus-backup compact"
                ];
            LoadCredential = [
              "borg-passphrase:${toString cfg.passphraseFile}"
              "ssh-key:${toString cfg.maintenance.sshKeyFile}"
              "known-hosts:${toString cfg.knownHostsFile}"
            ];
            StateDirectory = "incus-backup";
            StateDirectoryMode = "0700";
            CacheDirectory = "incus-backup";
            CacheDirectoryMode = "0700";
            UMask = "0077";
          };
        };
        incus-backup = backupService;
        "incus-backup-service@" = backupService // {
          description = "Back up one production service before root rotation";
          serviceConfig = backupService.serviceConfig // {
            ExecStart =
              if cfg.package == null then "/bin/false" else "${cfg.package}/bin/incus-backup run-service %i";
          };
        };
        incus-backup-verify = {
          description = "Verify production Incus Borg backup data";
          path = borgPath;
          environment = borgEnvironment;
          after = [ "network-online.target" ];
          wants = [ "network-online.target" ];
          unitConfig.RequiresMountsFor = [ "/persist" ];
          serviceConfig = {
            Type = "oneshot";
            User = "root";
            ExecStart = if cfg.package == null then "/bin/false" else "${cfg.package}/bin/incus-backup verify";
            LoadCredential = borgCredentials;
            StateDirectory = "incus-backup";
            StateDirectoryMode = "0700";
            CacheDirectory = "incus-backup";
            CacheDirectoryMode = "0700";
            UMask = "0077";
          };
        };
      };
      timers = {
        incus-backup-maintain = mkIf cfg.maintenance.enable {
          description = "Production backup retention schedule";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.maintenance.schedule;
            Persistent = true;
            Unit = "incus-backup-maintain.service";
          };
        };
        incus-backup = {
          description = "Daily production Incus service backup schedule";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.schedule;
            Persistent = true;
            AccuracySec = "1min";
            Unit = "incus-backup.service";
          };
        };
        incus-backup-verify = {
          description = "Weekly production Incus Borg data verification schedule";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.verificationSchedule;
            Persistent = true;
            AccuracySec = "1min";
            Unit = "incus-backup-verify.service";
          };
        };
      };
    };
  };
}
