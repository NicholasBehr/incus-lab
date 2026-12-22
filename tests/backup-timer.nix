{ nixpkgs, pkgs }:
let
  runner = pkgs.writeShellScriptBin "backup-guests" ''
    echo fixture
  '';
  configured = nixpkgs.lib.nixosSystem {
    system = "x86_64-linux";
    modules = [
      ../modules/nixos/backup-guests.nix
      {
        fileSystems."/persist" = {
          device = "fast/host/persist";
          fsType = "zfs";
          neededForBoot = true;
        };
        services.incusBackup = {
          enable = true;
          package = runner;
          schedule = "*-*-* 03:17:00";
          verificationSchedule = "Sat *-*-* 04:19:00";
          repositoryFile = "/var/lib/incus-backup-credentials/repository";
          passphraseFile = "/var/lib/incus-backup-credentials/passphrase";
          sshKeyFile = "/var/lib/incus-backup-credentials/ssh-key";
          knownHostsFile = "/var/lib/incus-backup-credentials/known-hosts";
          maintenance = {
            enable = true;
          };
        };
      }
    ];
  };
  pilot = nixpkgs.lib.nixosSystem {
    system = "x86_64-linux";
    modules = [
      ../modules/nixos/backup-guests.nix
      {
        users.users.admin.isNormalUser = true;
        services.incusBackup = {
          enable = true;
          package = runner;
          perInstance = {
            enable = true;
            appendOnlyConfirmed = true;
            enrollment.trust = {
              storage = "demo@storage.invalid";
              signer = "ssh-ed25519 " + nixpkgs.lib.concatStrings (nixpkgs.lib.replicate 68 "B");
              pin22 = "ssh-ed25519 " + nixpkgs.lib.concatStrings (nixpkgs.lib.replicate 68 "C");
              pin23 = "ssh-ed25519 " + nixpkgs.lib.concatStrings (nixpkgs.lib.replicate 68 "D");
              vault = "abcdefghijklmnopqrstuvwxyz";
            };
          };
          maintenance.enable = true;
        };
      }
    ];
  };
  staged = pilot.extendModules {
    modules = [ { services.incusBackup.perInstance.scheduling.enable = false; } ];
  };
  verificationOnly = pilot.extendModules {
    modules = [
      {
        services.incusBackup = {
          perInstance.incrementalRotation = true;
          perInstance.monitoring = {
            failureUnit = "notify.service";
            heartbeatUnit = "heartbeat.service";
          };
        };
      }
    ];
  };
  pruning = pilot.extendModules {
    modules = [ { services.incusBackup.maintenance.pruning.enable = true; } ];
  };
  windows = pruning.config.systemd.timers;
  dispatch = pilot.config.systemd.services."backup-guests-window@";
  disabled = nixpkgs.lib.nixosSystem {
    system = "x86_64-linux";
    modules = [ ../modules/nixos/backup-guests.nix ];
  };
  service = configured.config.systemd.services.backup-guests;
  timer = configured.config.systemd.timers.backup-guests;
  targetService = configured.config.systemd.services."backup-guests-service@";
  maintainService = configured.config.systemd.services.backup-guests-maintain;
  maintainTimer = configured.config.systemd.timers.backup-guests-maintain;
  verifyService = configured.config.systemd.services.backup-guests-verify;
  verifyTimer = configured.config.systemd.timers.backup-guests-verify;
in
assert !(configured.config.systemd.services ? "backup-guests-rotation@");
assert
  pilot.config.systemd.services."backup-guests-rotation@".serviceConfig.ExecStart
  == "${runner}/bin/backup-guests rotation-capture %i";
assert
  !(builtins.fromJSON pilot.config.environment.etc."backup-guests-instances.json".text)
  .incremental_rotation;
assert
  (builtins.fromJSON verificationOnly.config.environment.etc."backup-guests-instances.json".text)
  .incremental_rotation;
assert
  (builtins.fromJSON pilot.config.environment.etc."backup-guests-instances.json".text)
  .verificationWorkers == 4;
assert !(configured.config.users.users ? backup-enroll);
assert !(pilot.config.users.users ? backup-enroll);
assert !pilot.config.services.openssh.enable;
assert builtins.any (p: p.name == "backup-enroll-relay") pilot.config.environment.systemPackages;
assert !(staged.config.systemd.timers ? "backup-guests-window@night");
assert !(staged.config.systemd.timers ? backup-guests-monitor-health);
assert !(staged.config.systemd.timers ? backup-guests-maintain);
assert !(staged.config.systemd.timers ? backup-guests-verify);
assert verificationOnly.config.systemd.timers ? backup-guests-verify;
assert !(verificationOnly.config.systemd.timers ? backup-guests-maintain);
assert
  verificationOnly.config.systemd.services.backup-guests-monitor-health.unitConfig.OnSuccess
  == "heartbeat.service";
assert
  verificationOnly.config.systemd.services."backup-guests-window@".onFailure == [ "notify.service" ];
assert windows ? backup-guests-monitor-doctor;
assert !(windows ? backup-guests);
assert !(windows ? backup-guests-verify);
assert windows.backup-guests-maintain.timerConfig.OnCalendar == "*-*-01 05:00:00 Europe/Zurich";
assert builtins.all
  (
    name:
    windows."backup-guests-window@${name}".timerConfig.Persistent
    && windows."backup-guests-window@${name}".timerConfig.RandomizedDelaySec == "60min"
  )
  [
    "night"
    "morning"
    "afternoon"
    "evening"
  ];
assert
  windows."backup-guests-window@afternoon".timerConfig.OnCalendar == "*-*-* 15:15:00 Europe/Zurich";
assert dispatch.serviceConfig.ExecStart == "${runner}/bin/backup-guests dispatch %i";
assert dispatch.serviceConfig.LoadCredential == [ ];
assert !(dispatch.environment ? BORG_PASSCOMMAND);
assert service.serviceConfig.ExecStart == "${runner}/bin/backup-guests run --yes --wait";
assert builtins.elem "borg-passphrase:/var/lib/incus-backup-credentials/passphrase"
  service.serviceConfig.LoadCredential;
assert builtins.elem "repository:/var/lib/incus-backup-credentials/repository"
  service.serviceConfig.LoadCredential;
assert nixpkgs.lib.hasPrefix "/nix/store/" service.environment.BORG_PASSCOMMAND;
assert builtins.elem "incus.service" service.requires;
assert builtins.elem "/persist" service.unitConfig.RequiresMountsFor;
assert targetService.serviceConfig.ExecStart == "${runner}/bin/backup-guests run %i --yes --wait";
assert targetService.serviceConfig.RuntimeDirectoryPreserve == "yes";
assert targetService.serviceConfig.LoadCredential == service.serviceConfig.LoadCredential;
assert targetService.environment == service.environment;
assert targetService.path == service.path;
assert timer.timerConfig.OnCalendar == "*-*-* 03:17:00";
assert timer.timerConfig.Persistent;
assert timer.timerConfig.Unit == "backup-guests.service";
assert verifyService.serviceConfig.ExecStart == "${runner}/bin/backup-guests verify --wait";
assert verifyService.serviceConfig.LoadCredential == service.serviceConfig.LoadCredential;
assert service.environment.BORG_REPO_FILE == "%d/repository";
assert !(service.environment ? BORG_REPO);
assert verifyService.environment.BORG_REPO_FILE == service.environment.BORG_REPO_FILE;
assert service.environment.BORG_HOST_ID == "%H@%m";
assert verifyService.environment.BORG_HOST_ID == service.environment.BORG_HOST_ID;
assert service.environment.BORG_SECURITY_DIR == "/var/lib/incus-backup/borg-security";
assert verifyService.environment.BORG_PASSCOMMAND == service.environment.BORG_PASSCOMMAND;
assert verifyService.environment.BORG_RSH == service.environment.BORG_RSH;
assert verifyTimer.timerConfig.OnCalendar == "Sat *-*-* 04:19:00";
assert verifyTimer.timerConfig.Persistent;
assert verifyTimer.timerConfig.Unit == "backup-guests-verify.service";
assert !(disabled.config.systemd.timers ? backup-guests);
assert !(disabled.config.systemd.timers ? backup-guests-verify);
assert !(disabled.config.systemd.timers ? backup-guests-maintain);
assert maintainTimer.timerConfig.Persistent;
assert maintainTimer.timerConfig.OnCalendar == "Sun *-*-* 05:00:00";
assert maintainTimer.timerConfig.Unit == "backup-guests-maintain.service";
assert builtins.elem "backup-guests.service" verifyService.after;
assert builtins.elem "backup-guests.service" maintainService.after;
assert builtins.elem "backup-guests-verify.service" maintainService.after;
assert maintainService.path == service.path;
assert maintainService.requires == service.requires;
assert maintainService.unitConfig.RequiresMountsFor == service.unitConfig.RequiresMountsFor;
assert
  configured.config.systemd.services.backup-guests-maintain.serviceConfig.LoadCredential
  == service.serviceConfig.LoadCredential;
assert
  configured.config.systemd.services.backup-guests-maintain.serviceConfig.ExecStart
  == "${runner}/bin/backup-guests prune --yes --wait";
true
