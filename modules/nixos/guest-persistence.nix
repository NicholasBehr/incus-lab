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
  scratch = pkgs.callPackage ../../packages/guest-scratch/package.nix { };
  package = pkgs.callPackage ../../packages/guest-state/package.nix { };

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
    scratch = mkEnableOption "a separate unbacked scratch filesystem";
    secondary = mkOption {
      type = types.bool;
      default = false;
      description = "Require /persist-data.";
    };
    declaration = mkOption {
      type = types.attrs;
      internal = true;
      readOnly = true;
      description = "Nonsecret persistence/identity declaration shared without serializing store references.";
      default = {
        project = if cfg.project == null then "" else cfg.project;
        service = if cfg.name == null then "" else cfg.name;
        identity_client = if cfg.identityFromIncus then "${pkgs.curl}/bin/curl" else null;
        instance_type = cfg.instanceType;
        inherit (cfg) secondary;
      };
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
            cfg.project == null && cfg.name == null
          else
            cfg.project != null && cfg.name != null;
        message = "Incus persistence identity requires no static project/name; static identity requires both";
      }
      {
        assertion = cfg.guardedServices != [ ];
        message = "incusGuestPersistence requires at least one guarded service";
      }
    ];
    environment.systemPackages = [ package ] ++ lib.optional cfg.scratch scratch;
    environment.etc."guest-state.json".text = builtins.toJSON cfg.declaration;
    systemd.services = {
      incus-guest-persistence = {
        description = "Validate Incus service persistence mounts";
        after = [ "local-fs.target" ];
        path = [
          pkgs.util-linux
          pkgs.coreutils
        ];
        # Every dependent unit may invoke this short guard during the same boot.
        unitConfig.StartLimitIntervalSec = 0;
        serviceConfig.Type = "oneshot";
        script = "${package}/bin/guest-state prepare";
      };
    }
    // lib.genAttrs cfg.guardedServices (_: {
      requires = [ "incus-guest-persistence.service" ];
      after = [ "incus-guest-persistence.service" ];
      # Applications may use User=/DynamicUser= and hide credential/metadata
      # paths. Validate guest mounts as root before entering that sandbox.
      serviceConfig.ExecStartPre = [
        "+${package}/bin/guest-state status"
      ]
      ++ lib.optional cfg.scratch "+${scratch}/bin/guest-scratch status";
    });
  };
}
