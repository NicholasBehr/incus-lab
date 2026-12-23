# An imported guest declares one-shot checks. Scheduling and event delivery
# belong to the host. The executable runs checks concurrently without a shell.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.guestHealth;
  runner = pkgs.callPackage ../../packages/guest-health/package.nix { };
  state = pkgs.callPackage ../../packages/guest-state/package.nix { };
  commands = lib.types.attrsOf (lib.types.listOf lib.types.str);
  unitChecks = lib.genAttrs cfg.units (unit: [
    "${pkgs.systemd}/bin/systemctl"
    "is-active"
    "--quiet"
    unit
  ]);
  required = {
    persistence = [
      "${state}/bin/guest-state"
      "status"
    ];
  }
  // unitChecks
  // cfg.checks;
  all = required // cfg.optionalChecks;
  checks = lib.mapAttrs (id: argv: {
    inherit argv;
    required = required ? ${id};
  }) all;
in
{
  options.services.guestHealth = {
    units = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "A required active-unit check for each short systemd unit name.";
    };
    checks = lib.mkOption {
      type = commands;
      default = { };
      description = "Required checks, keyed by public name with absolute argv.";
    };
    optionalChecks = lib.mkOption {
      type = commands;
      default = { };
      description = "Additional checks that can degrade health without blocking readiness.";
    };
  };
  config = {
    assertions = [
      {
        assertion =
          builtins.length (builtins.attrNames all) == 1
          + builtins.length cfg.units
          + builtins.length (builtins.attrNames cfg.checks)
          + builtins.length (builtins.attrNames cfg.optionalChecks);
        message = "Guest check names must be unique and persistence is reserved.";
      }
      {
        assertion =
          builtins.length (builtins.attrNames all) <= 32
          && lib.all (
            id:
            builtins.match "[a-z0-9][a-z0-9-]{0,62}" id != null
            && all.${id} != [ ]
            && lib.hasPrefix "/" (builtins.head all.${id})
          ) (builtins.attrNames all);
        message = "Guest health checks require short names and absolute commands, up to 32 entries.";
      }
    ];
    environment.etc."guest-health.json".text = builtins.toJSON checks;
    environment.systemPackages = [ runner ];
  };
}
