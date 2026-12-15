{ nixpkgs, pkgs }:
let
  runner = pkgs.writeShellScriptBin "incus-backup" ''
    echo fixture
  '';
  configured = nixpkgs.lib.nixosSystem {
    system = "x86_64-linux";
    modules = [
      ../modules/nixos/incus-backup.nix
      {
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
  disabled = nixpkgs.lib.nixosSystem {
    system = "x86_64-linux";
    modules = [ ../modules/nixos/incus-backup.nix ];
  };
  service = configured.config.systemd.services.incus-backup;
  timer = configured.config.systemd.timers.incus-backup;
  targetService = configured.config.systemd.services."incus-backup-service@";
  maintainService = configured.config.systemd.services.incus-backup-maintain;
  verifyService = configured.config.systemd.services.incus-backup-verify;
  verifyTimer = configured.config.systemd.timers.incus-backup-verify;
in
assert service.serviceConfig.ExecStart == "${runner}/bin/incus-backup run";
assert builtins.elem "borg-passphrase:/var/lib/incus-backup-credentials/passphrase"
  service.serviceConfig.LoadCredential;
assert builtins.elem "repository:/var/lib/incus-backup-credentials/repository"
  service.serviceConfig.LoadCredential;
assert nixpkgs.lib.hasPrefix "/nix/store/" service.environment.BORG_PASSCOMMAND;
assert builtins.elem "incus.service" service.requires;
assert builtins.elem "/persist" service.unitConfig.RequiresMountsFor;
assert targetService.serviceConfig.ExecStart == "${runner}/bin/incus-backup run-service %i";
assert targetService.serviceConfig.LoadCredential == service.serviceConfig.LoadCredential;
assert targetService.environment == service.environment;
assert targetService.path == service.path;
assert timer.timerConfig.OnCalendar == "*-*-* 03:17:00";
assert timer.timerConfig.Persistent;
assert timer.timerConfig.Unit == "incus-backup.service";
assert verifyService.serviceConfig.ExecStart == "${runner}/bin/incus-backup verify";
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
assert verifyTimer.timerConfig.Unit == "incus-backup-verify.service";
assert !(disabled.config.systemd.timers ? incus-backup);
assert !(disabled.config.systemd.timers ? incus-backup-verify);
assert maintainService.path == service.path;
assert maintainService.requires == service.requires;
assert maintainService.unitConfig.RequiresMountsFor == service.unitConfig.RequiresMountsFor;
assert
  configured.config.systemd.services.incus-backup-maintain.serviceConfig.LoadCredential
  == service.serviceConfig.LoadCredential;
assert
  configured.config.systemd.services.incus-backup-maintain.serviceConfig.ExecStart
  == "${runner}/bin/incus-backup prune";
true
