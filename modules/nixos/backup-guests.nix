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
  separate = cfg.perInstance.enable;
  enrollment = cfg.perInstance.enrollment;
  scheduled = !separate || cfg.perInstance.scheduling.enable;
  prune = if separate then cfg.maintenance.pruning.enable else cfg.maintenance.enable;
  monitor = separate && cfg.perInstance.monitoring.enable;
  onFailure = lib.optional (
    monitor && cfg.perInstance.monitoring.failureUnit != null
  ) cfg.perInstance.monitoring.failureUnit;
  bridge = separate && enrollment != null;
  manager = pkgs.callPackage ../../packages/service-manager/package.nix { };
  console = pkgs.writeShellScriptBin "backup" ''
    export PATH=${pkgs.systemd}/bin:${pkgs.age}/bin:/run/current-system/sw/bin
    export BACKUP_HOST_RUNNER=${
      if cfg.package == null then "/bin/false" else "${cfg.package}/bin/backup-guests"
    }
    exec ${manager}/bin/backup-gateway "$@"
  '';
  deployConsole = pkgs.writeShellScriptBin "deploy" ''
    exec ${console}/bin/backup fleet "$@"
  '';
  relay = pkgs.writeShellScriptBin "backup-enroll-relay" ''
    exec ${manager}/bin/backup-enroll-relay "$@"
  '';
  borgEnvironment =
    if separate then
      { BORG_HOST_ID = "%H@%m"; }
    else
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
  borgCredentials =
    if separate then
      [ ]
    else
      [
        "borg-passphrase:${toString cfg.passphraseFile}"
        "ssh-key:${toString cfg.sshKeyFile}"
        "known-hosts:${toString cfg.knownHostsFile}"
      ]
      ++ lib.optional (cfg.repositoryFile != null) "repository:${toString cfg.repositoryFile}";
  backupService = {
    description = "Back up production Incus service persistence";
    inherit onFailure;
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
    perInstance = {
      enable = mkEnableOption "independent, enrolled production repositories";
      scheduling.enable = mkOption {
        type = types.bool;
        default = true;
        description = "Start capture and maintenance timers. Disable for supervised cutover.";
      };
      monitoring = {
        enable = mkOption {
          type = types.bool;
          default = cfg.perInstance.scheduling.enable;
          description = "Run local health checks and a daily remote catalog check.";
        };
        graceSeconds = mkOption {
          type = types.ints.between 0 86400;
          default = 10800;
          description = "Time from nominal capture window to overdue, including timer jitter.";
        };
        failureUnit = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "Optional local systemd notification unit for backup and monitoring failures.";
        };
        heartbeatUnit = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "Optional local systemd heartbeat unit after a successful health check.";
        };
      };
      enrollment = mkOption {
        default = null;
        description = "Signed workstation enrollment over a restricted SSH relay. Public values only.";
        type = types.nullOr (
          types.submodule {
            options = {
              trust = mkOption {
                type = types.submodule {
                  options = {
                    host = mkOption {
                      type = types.str;
                      default = config.networking.hostName;
                    };
                    storage = mkOption { type = types.str; };
                    pin22 = mkOption { type = types.strMatching "(ssh-ed25519|ssh-rsa) [A-Za-z0-9+/=]+"; };
                    vault = mkOption { type = types.strMatching "[a-z0-9]{26}"; };
                  }
                  // lib.genAttrs [ "signer" "pin23" ] (
                    _:
                    mkOption {
                      type = types.strMatching "ssh-ed25519 [A-Za-z0-9+/]{68}";
                    }
                  );
                };
              };
              adoptExisting = mkOption {
                type = types.listOf (types.strMatching "[a-f0-9]{32}");
                default = [ ];
                description = "Temporary migration exception for previously enrolled pilot service IDs.";
              };
            };
          }
        );
      };
      appendOnlyConfirmed = mkEnableOption "operator confirmation of server-enforced append-only isolation";
      bbr = mkOption {
        type = types.bool;
        default = true;
      };
      incremental = mkOption {
        type = types.bool;
        default = true;
        description = "Reuse recently verified volume chunks during scheduled backups and ordinary manual backup runs.";
      };
      incrementalRotation = mkEnableOption ''
        authenticated reuse of recent volume chunks for signed captures before and after root rotation.
        Corruption of reused data may remain undetected until the monthly full check
      '';
      workers = mkOption {
        type = types.ints.between 1 4;
        default = 4;
      };
      verificationWorkers = mkOption {
        type = types.ints.between 1 4;
        default = 4;
        description = "Concurrent independent repository checks, comparisons and catalog reads per command.";
      };
      randomizedDelay = mkOption {
        type = types.str;
        default = "60min";
      };
      windows = mkOption {
        type = types.submodule {
          options = lib.genAttrs [ "night" "morning" "afternoon" "evening" ] (
            name:
            mkOption {
              type = types.strMatching "([01][0-9]|2[0-3]):[0-5][0-9]";
              default =
                {
                  night = "03:15";
                  morning = "09:15";
                  afternoon = "15:15";
                  evening = "21:15";
                }
                .${name};
            }
          );
        };
        default = { };
      };
    };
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
      default = if separate then "*-*-01 05:00:00 Europe/Zurich" else "Sun *-*-* 03:00:00";
      description = "Systemd OnCalendar expression for full Borg data verification.";
    };
    maintenance = {
      enable = mkEnableOption "scheduled append-only Borg pruning";
      pruning.enable = mkOption {
        type = types.bool;
        default = cfg.maintenance.enable && !bridge;
        description = "Schedule logical retention in per-instance mode. Each prune includes a full check.";
      };
      verification.enable = mkOption {
        type = types.bool;
        default = true;
        description = "Schedule standalone full checks when per-instance pruning is off.";
      };
      schedule = mkOption {
        type = types.str;
        default = if separate then "*-*-01 05:00:00 Europe/Zurich" else "Sun *-*-* 05:00:00";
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
    users.groups.backup-session-list = mkIf bridge { members = [ "admin" ]; };
    environment.systemPackages = [
      console
      deployConsole
    ]
    ++ lib.optional bridge relay;
    boot.kernelModules = lib.optional (separate && cfg.perInstance.bbr) "tcp_bbr";
    environment.etc =
      if separate then
        {
          "backup-guests-instances.json".text = builtins.toJSON {
            scheduling = cfg.perInstance.scheduling.enable;
            incremental_rotation = cfg.perInstance.incrementalRotation;
            grace_seconds = cfg.perInstance.monitoring.graceSeconds;
            inherit (cfg.perInstance)
              bbr
              incremental
              enrollment
              workers
              verificationWorkers
              windows
              ;
          };
        }
      else
        {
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
        assertion =
          !cfg.perInstance.incrementalRotation
          || (bridge && scheduled && (prune || cfg.maintenance.verification.enable));
        message = "Incremental rotation requires signed per-instance enrollment and recurring full verification.";
      }
      {
        assertion =
          enrollment == null
          || (bridge && config.users.users ? admin && enrollment.trust.host == config.networking.hostName);
        message = "Signed enrollment requires per-instance mode, the local hostname and the Tailscale SSH admin user.";
      }
      {
        assertion =
          !separate
          || (
            cfg.perInstance.appendOnlyConfirmed
            && cfg.repository == ""
            && builtins.all (v: v == null) [
              cfg.repositoryFile
              cfg.passphraseFile
              cfg.sshKeyFile
              cfg.knownHostsFile
              cfg.recoveryCredentialDirectory
            ]
          );
        message = "Per-instance backups require confirmed restricted remote credentials and no shared repository configuration.";
      }
      {
        assertion = cfg.package != null;
        message = "incusBackup requires a runner package";
      }
      {
        assertion =
          if separate then
            true
          else if cfg.repositoryFile == null then
            lib.hasPrefix "ssh://" cfg.repository
          else
            cfg.repository == "" && validCredential cfg.repositoryFile;
        message = "incusBackup requires either an ssh:// repository URL or an absolute repositoryFile outside /nix/store";
      }
      {
        assertion =
          separate
          || builtins.all validCredential [
            cfg.passphraseFile
            cfg.sshKeyFile
            cfg.knownHostsFile
          ];
        message = "incusBackup credentials must be absolute host paths outside /nix/store";
      }
    ];
    systemd = {
      services = {
        backup-guests-monitor-health = mkIf monitor {
          description = "Check backup health and emit a heartbeat on success";
          inherit onFailure;
          inherit (backupService)
            path
            requires
            after
            wants
            ;
          environment.INCUS_BACKUP_MIN_FREE_BYTES = toString cfg.minimumFreeBytes;
          unitConfig =
            backupService.unitConfig
            // lib.optionalAttrs (cfg.perInstance.monitoring.heartbeatUnit != null) {
              OnSuccess = cfg.perInstance.monitoring.heartbeatUnit;
            };
          serviceConfig = {
            Type = "oneshot";
            UMask = "0077";
            ExecStart =
              if cfg.package == null then "/bin/false" else "${cfg.package}/bin/backup-guests health --json";
          };
        };
        backup-guests-monitor-doctor = mkIf monitor {
          description = "Inspect production backup catalogs";
          inherit onFailure;
          inherit (backupService)
            path
            requires
            after
            wants
            unitConfig
            ;
          environment.INCUS_BACKUP_MIN_FREE_BYTES = toString cfg.minimumFreeBytes;
          serviceConfig = {
            Type = "oneshot";
            UMask = "0077";
            ExecStart =
              if cfg.package == null then "/bin/false" else "${cfg.package}/bin/backup-guests doctor --json";
          };
        };
        backup-guests-maintain = mkIf prune {
          inherit onFailure;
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
        "backup-guests-window@" = mkIf separate (
          backupService
          // {
            description = "Back up services due in the %i window";
            serviceConfig = backupService.serviceConfig // {
              ExecStart =
                if cfg.package == null then "/bin/false" else "${cfg.package}/bin/backup-guests dispatch %i";
            };
          }
        );
        "backup-guests-service@" = backupService // {
          description = "Fully verify a backup of one production service";
          serviceConfig = backupService.serviceConfig // {
            ExecStart =
              if cfg.package == null then
                "/bin/false"
              else
                "${cfg.package}/bin/backup-guests run %i --yes --wait";
          };
        };
        "backup-guests-rotation@" = mkIf separate (
          backupService
          // {
            description = "Capture a fresh safety backup before root rotation";
            serviceConfig = backupService.serviceConfig // {
              ExecStart =
                if cfg.package == null then
                  "/bin/false"
                else
                  "${cfg.package}/bin/backup-guests rotation-capture %i";
            };
          }
        );
        backup-guests-verify = {
          inherit onFailure;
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
      timers =
        lib.optionalAttrs (separate && scheduled) (
          lib.mapAttrs' (
            name: time:
            lib.nameValuePair "backup-guests-window@${name}" {
              wantedBy = [ "timers.target" ];
              timerConfig = {
                OnCalendar = "*-*-* ${time}:00 Europe/Zurich";
                RandomizedDelaySec = cfg.perInstance.randomizedDelay;
                AccuracySec = "1min";
                Persistent = true;
                Unit = "backup-guests-window@${name}.service";
              };
            }
          ) cfg.perInstance.windows
        )
        // {
          backup-guests-monitor-health = mkIf monitor {
            wantedBy = [ "timers.target" ];
            timerConfig = {
              OnBootSec = "10min";
              OnUnitActiveSec = "30min";
              Unit = "backup-guests-monitor-health.service";
            };
          };
          backup-guests-monitor-doctor = mkIf monitor {
            wantedBy = [ "timers.target" ];
            timerConfig = {
              OnCalendar = "*-*-* 12:00:00 Europe/Zurich";
              RandomizedDelaySec = "30min";
              Persistent = true;
              Unit = "backup-guests-monitor-doctor.service";
            };
          };
          backup-guests-maintain = mkIf (scheduled && prune) {
            description = "Production backup retention schedule";
            wantedBy = [ "timers.target" ];
            timerConfig = {
              OnCalendar = cfg.maintenance.schedule;
              Persistent = true;
              Unit = "backup-guests-maintain.service";
            };
          };
          backup-guests = mkIf (!separate) {
            description = "Daily production Incus service backup schedule";
            wantedBy = [ "timers.target" ];
            timerConfig = {
              OnCalendar = cfg.schedule;
              Persistent = true;
              AccuracySec = "1min";
              Unit = "backup-guests.service";
            };
          };
          # Apply already checks all encrypted data before pruning.
          backup-guests-verify =
            mkIf (!separate || (scheduled && !prune && cfg.maintenance.verification.enable))
              {
                description = "Production Incus Borg data verification schedule";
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
