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
  borgEnvironment =
    (
      if cfg.repositoryFile == null then
        { BORG_REPO = cfg.repository; }
      else
        { BORG_REPO_FILE = "%d/repository"; }
    )
    // {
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
  ]
  ++ lib.optional (cfg.repositoryFile != null) "repository:${toString cfg.repositoryFile}";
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
      ExecStart =
        if cfg.package == null then "/bin/false" else "${cfg.package}/bin/backup-guests run --yes --wait";
      LoadCredential = borgCredentials;
      StateDirectory = "incus-backup";
      StateDirectoryMode = "0700";
      CacheDirectory = "incus-backup";
      CacheDirectoryMode = "0700";
      RuntimeDirectory = "incus-backup";
      RuntimeDirectoryMode = "0700";
      # Other backup units may already be queued on the journal lock.
      RuntimeDirectoryPreserve = "yes";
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
      description = "Completed backup runner package with an backup-guests run command.";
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
      enable = mkEnableOption "scheduled append-only Borg pruning";
      schedule = mkOption {
        type = types.str;
        default = "Sun *-*-* 05:00:00";
        description = "Systemd calendar for per-service append-only retention.";
      };
    };
    recoveryCredentialDirectory = mkOption {
      type = types.nullOr types.str;
      default = if cfg.repositoryFile == null then null else builtins.dirOf cfg.repositoryFile;
      description = "Enrollment credential directory used only by interactive recovery-export.";
    };
    repository = mkOption {
      type = types.str;
      default = "";
      description = "SSH Borg repository URL, if repositoryFile is not used.";
    };
    repositoryFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Host-local repository URL file written by enroll-service, outside the Nix store.";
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
    environment.etc = {
      "backup-guests-environment.json".text = builtins.toJSON {
        BORG_REPO = cfg.repository;
        BORG_REPO_FILE = cfg.repositoryFile;
        BORG_PASSCOMMAND = "${pkgs.coreutils}/bin/cat ${lib.escapeShellArg (toString cfg.passphraseFile)}";
        BORG_RSH = "${pkgs.openssh}/bin/ssh -i ${lib.escapeShellArg (toString cfg.sshKeyFile)} -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=${lib.escapeShellArg (toString cfg.knownHostsFile)} -o PasswordAuthentication=no -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=3";
        BORG_BASE_DIR = "/var/cache/incus-backup/borg";
        BORG_SECURITY_DIR = "/var/lib/incus-backup/borg-security";
      };
    }
    // lib.optionalAttrs (cfg.recoveryCredentialDirectory != null) {
      "backup-guests-recovery.json".text = builtins.toJSON {
        identity = {
          project = "";
          service = config.networking.hostName;
          instance_type = "host";
          persistence_source = config.fileSystems."/persist".device;
        };
        state_dir = cfg.recoveryCredentialDirectory;
        binary = "${pkgs.openssh}/bin/ssh-keygen";
      };
    };
    assertions = [
      {
        assertion = cfg.package != null;
        message = "incusBackup requires a runner package";
      }
      {
        assertion =
          if cfg.repositoryFile == null then
            lib.hasPrefix "ssh://" cfg.repository
          else
            cfg.repository == "" && validCredential cfg.repositoryFile;
        message = "incusBackup requires either an ssh:// repository URL or an absolute repositoryFile outside /nix/store";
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
        backup-guests-maintain = mkIf cfg.maintenance.enable {
          description = "Prune production Borg archives and managed ZFS snapshots";
          environment = borgEnvironment;
          inherit (backupService)
            path
            requires
            wants
            unitConfig
            ;
          # Order persistent timers on catch-up without pulling other jobs in.
          after = backupService.after ++ [
            "backup-guests.service"
            "backup-guests-verify.service"
          ];
          serviceConfig = {
            Type = "oneshot";
            User = "root";
            ExecStart =
              if cfg.package == null then "/bin/false" else "${cfg.package}/bin/backup-guests prune --yes --wait";
            LoadCredential = borgCredentials;
            StateDirectory = "incus-backup";
            StateDirectoryMode = "0700";
            CacheDirectory = "incus-backup";
            CacheDirectoryMode = "0700";
            UMask = "0077";
          };
        };
        backup-guests = backupService;
        "backup-guests-service@" = backupService // {
          description = "Back up one production service before root rotation";
          serviceConfig = backupService.serviceConfig // {
            ExecStart =
              if cfg.package == null then
                "/bin/false"
              else
                "${cfg.package}/bin/backup-guests run %i --yes --wait";
          };
        };
        backup-guests-verify = {
          description = "Verify production Incus Borg backup data";
          path = borgPath;
          environment = borgEnvironment;
          after = [
            "network-online.target"
            "backup-guests.service"
          ];
          wants = [ "network-online.target" ];
          unitConfig.RequiresMountsFor = [ "/persist" ];
          serviceConfig = {
            Type = "oneshot";
            User = "root";
            ExecStart =
              if cfg.package == null then "/bin/false" else "${cfg.package}/bin/backup-guests verify --wait";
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
        backup-guests-maintain = mkIf cfg.maintenance.enable {
          description = "Production backup retention schedule";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.maintenance.schedule;
            Persistent = true;
            Unit = "backup-guests-maintain.service";
          };
        };
        backup-guests = {
          description = "Daily production Incus service backup schedule";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.schedule;
            Persistent = true;
            AccuracySec = "1min";
            Unit = "backup-guests.service";
          };
        };
        backup-guests-verify = {
          description = "Weekly production Incus Borg data verification schedule";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.verificationSchedule;
            Persistent = true;
            AccuracySec = "1min";
            Unit = "backup-guests-verify.service";
          };
        };
      };
    };
  };
}
