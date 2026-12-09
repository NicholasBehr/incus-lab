{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.serviceEnrollment;
  credentialType = lib.types.submodule (
    { name, ... }: {
      options = {
        name = lib.mkOption {
          type = lib.types.str;
          default = name;
          readOnly = true;
        };
        kind = lib.mkOption {
          type = lib.types.enum [
            "tailscale"
            "codex"
            "github"
            "incus-test"
          ];
        };
        binary = lib.mkOption {
          type = lib.types.str;
          description = "Absolute provider CLI path in the replaceable root.";
        };
        stateDir = lib.mkOption {
          type = lib.types.str;
          description = "Provider-managed directory on /persist.";
        };
        uid = lib.mkOption { type = lib.types.int; };
        gid = lib.mkOption { type = lib.types.int; };
        home = lib.mkOption { type = lib.types.str; };
        hostname = lib.mkOption {
          type = lib.types.str;
          default = "";
        };
        tag = lib.mkOption {
          type = lib.types.str;
          default = "";
        };
        remote = lib.mkOption {
          type = lib.types.str;
          default = "";
        };
        endpoint = lib.mkOption {
          type = lib.types.str;
          default = "";
        };
      };
    }
  );
  package = pkgs.callPackage ../../packages/service-enroll/package.nix { };
  persistedDirectories = config.environment.persistence."/persist".directories or [ ];
  isPersisted =
    credential:
    lib.hasPrefix "/persist/" credential.stateDir
    || builtins.any (entry: entry.directory == credential.stateDir) persistedDirectories;
  credentials = lib.mapAttrsToList (_: value: {
    inherit (value)
      name
      kind
      binary
      uid
      gid
      home
      hostname
      tag
      remote
      endpoint
      ;
    state_dir = value.stateDir;
  }) cfg.credentials;
in
{
  options.services.serviceEnrollment = {
    enable = lib.mkEnableOption "operator-only service credential enrollment CLI";
    project = lib.mkOption {
      type = lib.types.nullOr (
        lib.types.enum [
          "prod"
          "test"
        ]
      );
      default = null;
    };
    service = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "[a-z][a-z0-9-]*");
      default = null;
    };
    instanceType = lib.mkOption {
      type = lib.types.enum [
        "container"
        "virtual-machine"
      ];
    };
    credentials = lib.mkOption {
      type = lib.types.attrsOf credentialType;
      default = { };
      description = "Non-secret enrollment declarations. Provider state belongs on the service persistence volume.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion =
          config.services.incusGuestPersistence.enable
          && cfg.project == config.services.incusGuestPersistence.project
          && cfg.service == config.services.incusGuestPersistence.name
          && cfg.instanceType == config.services.incusGuestPersistence.instanceType;
        message = "serviceEnrollment identity must match the guarded Incus service persistence declaration";
      }
      {
        assertion = builtins.all isPersisted (builtins.attrValues cfg.credentials);
        message = "every serviceEnrollment stateDir must be mapped from /persist or lie beneath it";
      }
    ];
    environment.systemPackages = [ package ];
    environment.etc."service-enrollment.json" = {
      text = builtins.toJSON {
        project = if cfg.project == null then "" else cfg.project;
        service = if cfg.service == null then "" else cfg.service;
        identity_client =
          if config.services.incusGuestPersistence.identityFromIncus then "${pkgs.curl}/bin/curl" else null;
        secondary = config.services.incusGuestPersistence.secondary;
        instance_type = cfg.instanceType;
        inherit credentials;
      };
      mode = "0400";
    };
  };
}
