{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.serviceDeployment;
in
{
  options.services.serviceDeployment = {
    enable = lib.mkEnableOption "host-local service deployment CLI";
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
      (pkgs.callPackage ../../packages/service-deploy/package.nix { })
      (pkgs.callPackage ../../packages/incus-backup/package.nix { })
      pkgs.gh
    ];
    environment.etc."service-deployment.json".text = builtins.toJSON {
      inherit (cfg) repository checkout;
      fetch_user = cfg.fetchUser;
    };
  };
}
