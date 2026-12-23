{
  config,
  pkgs,
  lib,
  ...
}:
let
  site = config.lab.incusHost or { };
  scheduled = site.scheduled or false;
  enabled = scheduled && (site.automaticHost or false);
  worker = args: {
    after = [
      "incus.service"
      "incus-preseed.service"
      "network-online.target"
      "tailscaled.service"
    ]
    ++ lib.optional (args != "auto-boot") "backup-guests-window@night.service";
    wants = [ "network-online.target" ];
    # The worker can switch its own system. Do not kill it during activation.
    restartIfChanged = false;
    stopIfChanged = false;
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "/run/current-system/sw/bin/backup _machine ${args}";
      UMask = "0077";
      TimeoutStartSec = "2h";
    };
  };
in
{
  # Record compatibility in each generation, including offline rollback targets.
  environment.etc."incus-platform.json".text = builtins.toJSON {
    protocol = 1;
    host = config.networking.hostName;
    incus = toString config.virtualisation.incus.package;
    zfs = toString config.boot.zfs.package;
    stateVersion = config.system.stateVersion;
    secureBoot = config.boot.lanzaboote.enable or false;
    revision = config.system.configurationRevision;
  };
  environment.systemPackages = [ pkgs.util-linux ];
  environment.etc."incus-automatic-host" = lib.mkIf enabled { text = "1\n"; };
  environment.etc."incus-automatic-guests" = lib.mkIf (scheduled && (site.automaticGuests or false)) {
    text = "1\n";
  };
  systemd.services."incus-host-auto@" = lib.mkIf enabled (
    (worker "auto-plan %i")
    // {
      description = "Upgrade this host after verified overnight backups";
    }
  );
  # Install recovery even on generations which disable future automation.
  systemd.services.incus-host-resume = (worker "auto-boot") // {
    description = "Verify a staged Incus host boot and report guest health";
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExists = "/var/lib/incus-backup/host/automatic.json";
  };
}
