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
assert builtins.elem "incus.service" service.requires;
assert builtins.elem "/persist" service.unitConfig.RequiresMountsFor;
assert timer.timerConfig.OnCalendar == "*-*-* 03:17:00";
assert timer.timerConfig.Persistent;
assert timer.timerConfig.Unit == "incus-backup.service";
assert !(disabled.config.systemd.timers ? incus-backup);
true
