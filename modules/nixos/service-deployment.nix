{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.serviceDeployment;
  deploy = pkgs.callPackage ../../packages/deploy-guest/package.nix { };
in
{
  options.services.serviceDeployment = {
    enable = lib.mkEnableOption "host-local service deployment CLI";
    capabilities = lib.mkOption {
      type = lib.types.nullOr lib.types.attrs;
      default = null;
      internal = true;
    };
    syncKinds = lib.mkOption {
      type = lib.types.nullOr (lib.types.listOf lib.types.str);
      default = null;
    };
    sync = lib.mkEnableOption "periodic production image imports from GitHub Actions";
    repository = lib.mkOption { type = lib.types.strMatching "[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+"; };
    checkout = lib.mkOption {
      type = lib.types.str;
      default = "/home/admin/incus-lab";
    };
    fetchUser = lib.mkOption {
      type = lib.types.str;
      default = "admin";
    };
  };
  config = lib.mkIf cfg.enable {
    environment.systemPackages = [
      deploy
      (pkgs.callPackage ../../packages/backup-guests/package.nix { })
      pkgs.gh
    ];
    systemd.services.guest-image-sync = lib.mkIf cfg.sync {
      description = "Import verified guest releases into Incus";
      after = [
        "network-online.target"
        "incus.service"
      ];
      wants = [ "network-online.target" ];
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${deploy}/bin/deploy-guest sync prod";
        UMask = "0077";
        Nice = 15;
      };
    };
    systemd.timers.guest-image-sync = lib.mkIf cfg.sync {
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnBootSec = "5min";
        OnUnitInactiveSec = "5min";
      };
    };
    environment.etc."deploy-guest.json".text = builtins.toJSON (
      {
        inherit (cfg) repository checkout;
        fetch_user = cfg.fetchUser;
      }
      // lib.optionalAttrs (cfg.capabilities != null) { inherit (cfg) capabilities; }
      // lib.optionalAttrs (cfg.syncKinds != null) { sync_kinds = cfg.syncKinds; }
    );
  };
}
