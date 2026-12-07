{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.incusGuestPersistence;
  inherit (lib)
    mkEnableOption
    mkIf
    mkOption
    types
    ;
  checker = ./scripts/check-service-mount.sh;
  check = role: ''
    ${pkgs.bash}/bin/bash ${checker} ${
      lib.escapeShellArgs [
        cfg.project
        cfg.name
        role
        "/${role}"
        "${cfg.name}-${role}"
        cfg.instanceType
      ]
    }
  '';
in
{
  options.services.incusGuestPersistence = {
    enable = mkEnableOption "Incus service persistence startup guard";
    project = mkOption {
      type = types.enum [
        "prod"
        "test"
      ];
      default = "prod";
    };
    name = mkOption {
      type = types.strMatching "[a-z][a-z0-9-]*";
      description = "Canonical Incus service name.";
    };
    instanceType = mkOption {
      type = types.enum [
        "container"
        "virtual-machine"
      ];
    };
    secondary = mkOption {
      type = types.bool;
      default = false;
      description = "Require /persist-data.";
    };
    guardedServices = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Application systemd service names that require persistence validation at every start.";
    };
  };

  config = mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.guardedServices != [ ];
        message = "incusGuestPersistence requires at least one guarded service";
      }
    ];
    systemd.services = {
      incus-guest-persistence = {
        description = "Validate Incus service persistence mounts";
        after = [ "local-fs.target" ];
        path = [
          pkgs.util-linux
          pkgs.coreutils
        ];
        serviceConfig.Type = "oneshot";
        script = check "persist" + lib.optionalString cfg.secondary (check "persist-data");
      };
    }
    // lib.genAttrs cfg.guardedServices (_: {
      requires = [ "incus-guest-persistence.service" ];
      after = [ "incus-guest-persistence.service" ];
    });
  };
}
