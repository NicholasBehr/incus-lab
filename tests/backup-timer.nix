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
          repository = "ssh://borg@example.invalid/./repo";
          passphraseFile = "/var/lib/incus-backup-credentials/passphrase";
          sshKeyFile = "/var/lib/incus-backup-credentials/ssh-key";
          knownHostsFile = "/var/lib/incus-backup-credentials/known-hosts";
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
in
assert service.serviceConfig.ExecStart == "${runner}/bin/incus-backup run";
assert builtins.elem "borg-passphrase:/var/lib/incus-backup-credentials/passphrase"
  service.serviceConfig.LoadCredential;
assert nixpkgs.lib.hasPrefix "/nix/store/" service.environment.BORG_PASSCOMMAND;
assert builtins.elem "incus.service" service.requires;
assert builtins.elem "/persist" service.unitConfig.RequiresMountsFor;
assert timer.timerConfig.OnCalendar == "*-*-* 03:17:00";
assert timer.timerConfig.Persistent;
assert timer.timerConfig.Unit == "incus-backup.service";
assert !(disabled.config.systemd.timers ? incus-backup);
true
