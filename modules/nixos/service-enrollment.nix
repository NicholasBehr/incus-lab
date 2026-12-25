{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.serviceEnrollment;
  isHost = cfg.instanceType == "host";
  guest = config.services.incusGuestPersistence or { };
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
            "borg"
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
        user = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
        };
        uid = lib.mkOption {
          type = lib.types.int;
          default = 0;
        };
        gid = lib.mkOption {
          type = lib.types.int;
          default = 0;
        };
        tailscaleSSH = lib.mkOption {
          type = lib.types.bool;
          default = false;
        };
        acceptDNS = lib.mkOption {
          type = lib.types.bool;
          default = true;
        };
        netfilterMode = lib.mkOption {
          type = lib.types.enum [
            "on"
            "off"
            "nodivert"
          ];
          default = "on";
        };
        gitCredentialHelper = lib.mkOption {
          type = lib.types.bool;
          default = false;
        };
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
  package = pkgs.callPackage ../../packages/enroll-service/package.nix { };
  persistedDirectories = config.environment.persistence."/persist".directories or [ ];
  isPersisted =
    credential:
    lib.hasPrefix "/persist/" credential.stateDir
    || builtins.any (
      entry:
      entry.directory == credential.stateDir || lib.hasPrefix "${entry.directory}/" credential.stateDir
    ) persistedDirectories;
  credentials = lib.mapAttrsToList (_: value: {
    inherit (value)
      name
      user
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
    tailscale_ssh = value.tailscaleSSH;
    accept_dns = value.acceptDNS;
    netfilter_mode = value.netfilterMode;
    git_credential_helper = value.gitCredentialHelper;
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
        "host"
      ];
    };
    providers = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            binary = lib.mkOption { type = lib.types.package; };
            required = lib.mkOption {
              type = lib.types.bool;
              default = false;
            };
          };
        }
      );
      default = { };
      description = "Service-owned status and enroll handlers. Only required providers gate aggregate readiness.";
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
        assertion = lib.all (
          key: builtins.match "[a-z][a-z0-9-]*" key != null && !(cfg.credentials ? ${key})
        ) (builtins.attrNames cfg.providers);
        message = "Enrollment providers require distinct credential names";
      }
      {
        assertion =
          if isHost then
            cfg.project == null
            && cfg.service == config.networking.hostName
            && config.fileSystems ? "/persist"
            && config.fileSystems."/persist".neededForBoot
          else
            (guest.enable or false)
            && cfg.project == guest.project
            && cfg.service == guest.name
            && cfg.instanceType == guest.instanceType;
        message = "serviceEnrollment requires matching guarded guest identity or a host with /persist neededForBoot";
      }
      {
        assertion = builtins.all isPersisted (builtins.attrValues cfg.credentials);
        message = "every serviceEnrollment stateDir must be mapped from /persist or lie beneath it";
      }
    ];
    environment.systemPackages = [
      ((import ./enrollment-cli.nix { inherit pkgs lib; }) package cfg.providers)
    ]
    ++ lib.optionals (builtins.any (c: c.gitCredentialHelper) (builtins.attrValues cfg.credentials)) [
      pkgs.git
      pkgs.gh
    ];
    environment.etc."enroll-service.json" = {
      text = builtins.toJSON {
        identity =
          if !isHost then
            guest.declaration
          else
            {
              project = "";
              inherit (cfg) service;
              instance_type = "host";
              persistence_source = config.fileSystems."/persist".device;
            };
        inherit credentials;
      };
      mode = "0400";
    };
  };
}
