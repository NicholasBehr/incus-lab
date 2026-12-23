{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.lab.incusHost;
  capabilities = {
    inherit (cfg)
      pools
      nesting
      render
      virtualMachines
      ;
    profiles = map (p: p.name) (
      builtins.filter (p: p.project == "prod") config.virtualisation.incus.preseed.profiles
    );
  };
  size = types.strMatching "[1-9][0-9]*(MiB|GiB|TiB)";
  budget = types.submodule {
    options = {
      memory = mkOption { type = size; };
      cpu = mkOption {
        type = types.nullOr types.ints.positive;
        default = null;
      };
      disk = mkOption { type = types.attrsOf (types.nullOr size); };
    };
  };
in
{
  options.lab.incusHost = {
    pools = mkOption {
      type = types.listOf (
        types.enum [
          "fast"
          "bulk"
        ]
      );
    };
    budgets = {
      prod = mkOption { type = budget; };
      test = mkOption { type = budget; };
    };
    render = mkOption { type = types.bool; };
    nesting = mkOption { type = types.bool; };
    virtualMachines = mkOption { type = types.bool; };
    radio = mkOption {
      type = types.nullOr types.str;
      default = null;
    };
    automaticHost = lib.mkEnableOption "automatic host upgrades after a complete nightly fleet backup";
    automaticGuests = mkOption {
      type = types.bool;
      default = true;
      description = "Upgrade eligible guests after scheduled backups.";
    };
    scheduled = mkOption {
      type = types.bool;
      default = true;
    };
    workers = mkOption {
      type = types.ints.positive;
      default = 2;
    };
  };
  config = {
    assertions = [
      {
        assertion =
          builtins.elem "fast" cfg.pools
          && lib.all (v: v != null) (builtins.attrValues cfg.budgets.test.disk)
          && lib.all (b: builtins.attrNames b.disk == lib.sort builtins.lessThan cfg.pools) (
            builtins.attrValues cfg.budgets
          );
        message = "Declare every pool including fast. Only prod can omit a disk cap with null.";
      }
    ];
    services.serviceDeployment.capabilities = capabilities;
    environment.etc."incus-host.json".text = builtins.toJSON (
      capabilities
      // {
        host = config.networking.hostName;
        inherit (cfg) budgets;
      }
    );
  };
}
