# Run the Incus daemon with AppArmor confinement and persistent state.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.incusExclusiveVirtiofs;
  paths = lib.concatMap (
    service:
    map (
      device:
      "/var/lib/incus/devices/${service.project}_${service.instance}/disk.${
        lib.replaceStrings [ "-" ] [ "--" ] device
      }.${lib.replaceStrings [ "-" ] [ "--" ] device}"
    ) service.devices
  ) cfg.services;
  virtiofs = pkgs.writeShellScriptBin "virtiofsd" ''
    owned=false
    for arg in "$@"; do
      case "$arg" in
        ${
          lib.concatMapStringsSep "|" (path: lib.escapeShellArg "--shared-dir=${path}") paths
        }) owned=true ;;
      esac
    done
    if "$owned"; then
      exec ${pkgs.virtiofsd}/bin/virtiofsd --allow-mmap "$@"
    fi
    exec ${pkgs.virtiofsd}/bin/virtiofsd "$@"
  '';
in
{
  options.services.incusExclusiveVirtiofs.services = lib.mkOption {
    default = [ ];
    description = ''
      Explicit VM persistence devices with exclusive guest access. Enables
      mmap without unsafe caching. These volumes must never be shared or
      accessed through the host while the VM runs; restore only while stopped.
      Device names and guest paths must be persist and/or persist-data.
    '';
    type = lib.types.listOf (
      lib.types.submodule {
        options = {
          project = lib.mkOption {
            type = lib.types.enum [
              "prod"
              "test"
            ];
          };
          instance = lib.mkOption { type = lib.types.strMatching "[a-zA-Z0-9][a-zA-Z0-9-]*"; };
          devices = lib.mkOption {
            type = lib.types.listOf (
              lib.types.enum [
                "persist"
                "persist-data"
              ]
            );
            default = [
              "persist"
              "persist-data"
            ];
          };
        };
      }
    );
  };

  config = {
    environment.etc."incus-exclusive-virtiofs.json".text = builtins.toJSON cfg.services;
    virtualisation.incus = {
      enable = true;
      # Standalone live certificate replacement requires a recent Incus CLI/server.
      # Restricted projects forbid boot.host_shutdown_timeout even on profiles.
      # Change only the server shutdown fallback, preserving low-level restrictions,
      # instance restart state, and the timeouts for explicit stop operations.
      package = pkgs.incus.overrideAttrs (old: {
        patches = old.patches ++ [ ./incus-host-shutdown.patch ];
      });
      ui.enable = true;
    };

    security.apparmor.enable = true;

    # The upstream Incus AppArmor policy includes this directory during early
    # boot, before a fresh Incus daemon has created its persistent state.
    systemd.services = {
      apparmor.serviceConfig.ExecStartPre = lib.mkBefore [
        "${pkgs.coreutils}/bin/install -d -m 0700 /var/lib/incus/security/apparmor/profiles"
      ];
      incus = {
        path = lib.mkIf (paths != [ ]) (lib.mkBefore [ virtiofs ]);
        requires = [ "apparmor.service" ];
        after = [ "apparmor.service" ];
      };
    };
    environment.persistence."/persist".directories = [ "/var/lib/incus" ];
  };
}
