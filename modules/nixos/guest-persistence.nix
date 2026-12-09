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
    identityFromIncus = mkEnableOption "runtime identity from the Incus guest API";
    project = mkOption {
      type = types.nullOr (
        types.enum [
          "prod"
          "test"
        ]
      );
      default = "prod";
    };
    name = mkOption {
      type = types.nullOr (types.strMatching "[a-z][a-z0-9-]*");
      default = null;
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
        assertion =
          if cfg.identityFromIncus then
            cfg.project == null && cfg.name == null && (config.services.serviceEnrollment.enable or false)
          else
            cfg.project != null && cfg.name != null;
        message = "runtime persistence identity requires enrollment and no static project/name; static identity requires both";
      }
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
        script =
          if cfg.identityFromIncus then
            "${pkgs.callPackage ../../packages/service-enroll/package.nix { }}/bin/service-enroll prepare"
          else
            check "persist" + lib.optionalString cfg.secondary (check "persist-data");
      };
    }
    // lib.genAttrs cfg.guardedServices (_: {
      requires = [ "incus-guest-persistence.service" ];
      after = [ "incus-guest-persistence.service" ];
    });
  };
}
