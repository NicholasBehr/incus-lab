libraries:
{ lib, pkgs, ... }:
let
  endpoints = import ../../lib/jellyfin-events.nix;
  events = pkgs.callPackage ../../packages/jellyfin-events/package.nix { };
  command = "${events}/bin/jellyfin-events";
  keys = "/persist/jellyfin-events";
  arguments = lib.escapeShellArgs (
    lib.concatMap (endpoint: [
      libraries.${endpoint.library}.path
      libraries.${endpoint.library}.type
    ]) (builtins.attrValues endpoints)
  );
  online = "/sys/class/net/e*";
in
{
  environment.systemPackages = [
    (pkgs.writeShellScriptBin "jellyfin-scan-key" ''
      set -eu
      export PATH=${
        lib.makeBinPath [
          pkgs.curl
          pkgs.systemd
        ]
      }
      /run/current-system/sw/bin/guest-state status >/dev/null
      systemctl is-active --quiet jellyfin
      exec ${command} enroll ${arguments}
    '')
  ];
  services.serviceTailscale.tcpForwards = lib.mapAttrs' (
    _: endpoint: lib.nameValuePair (toString endpoint.port) "tcp://127.0.0.1:${toString endpoint.port}"
  ) endpoints;
  services.incusGuestPersistence.guardedServices = [
    "jellyfin-scan-key"
  ]
  ++ map (role: "jellyfin-refresh-${role}@") (builtins.attrNames endpoints);
  # The NixOS container profile clears LoadCredential in zzz-lxc-service.conf.
  # Restore only this unit's local key after that generic drop-in.
  systemd.packages = lib.mapAttrsToList (
    role: _:
    pkgs.writeTextDir "lib/systemd/system/jellyfin-refresh-${role}@.service.d/zzzz-key.conf" ''
      [Service]
      LoadCredential=key:${keys}/key
    ''
  ) endpoints;
  systemd.sockets = lib.mapAttrs' (
    role: endpoint:
    lib.nameValuePair "jellyfin-refresh-${role}" {
      wantedBy = [ "sockets.target" ];
      unitConfig.ConditionPathExistsGlob = online;
      listenStreams = [ "127.0.0.1:${toString endpoint.port}" ];
      socketConfig = {
        Accept = true;
        MaxConnections = 2;
      };
    }
  ) endpoints;
  systemd.timers.jellyfin-scan-key = {
    wantedBy = [ "jellyfin.service" ];
    partOf = [ "jellyfin.service" ];
    unitConfig.ConditionPathExistsGlob = online;
    timerConfig = {
      OnActiveSec = "45s";
      OnUnitInactiveSec = "1min";
      AccuracySec = "5s";
    };
  };
  systemd.services = {
    jellyfin-scan-key = {
      requisite = [ "jellyfin.service" ];
      after = [ "jellyfin.service" ];
      unitConfig = {
        ConditionPathExistsGlob = online;
        ConditionPathExists = "!${keys}/key";
      };
      path = [
        pkgs.curl
        pkgs.util-linux
        pkgs.sqlite
      ];
      serviceConfig = {
        Type = "oneshot";
        UMask = "0077";
        ExecStart = "${command} provision ${arguments}";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ReadWritePaths = [
          keys
          "-/persist/jellyfin/data"
        ];
      };
    };
    jellyfin-state.serviceConfig.ExecStart = lib.mkAfter [
      "${pkgs.coreutils}/bin/install -d -m 0700 ${keys}"
    ];
  }
  // lib.mapAttrs' (
    role: endpoint:
    let
      library = libraries.${endpoint.library};
    in
    lib.nameValuePair "jellyfin-refresh-${role}@" {
      unitConfig = {
        ConditionPathExistsGlob = online;
        ConditionPathExists = "${keys}/key";
      };
      requisite = [
        "jellyfin.service"
        "library-reader.service"
      ];
      after = [
        "jellyfin.service"
        "library-reader.service"
      ];
      path = [ pkgs.curl ];
      serviceConfig = {
        User = "jellyfin";
        Group = "jellyfin";
        StandardInput = "socket";
        StandardOutput = "journal";
        ExecStart = "${command} receive ${lib.escapeShellArg library.path} ${lib.escapeShellArg library.type}";
        RuntimeMaxSec = 40;
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        PrivateDevices = true;
      };
    }
  ) endpoints;
}
