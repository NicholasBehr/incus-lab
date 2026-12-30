name:
{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  sync = name == "media-library";
  application =
    if
      builtins.elem name [
        "radarr"
        "sonarr"
      ]
    then
      (pkgs.callPackage ../../lib/arr-add-defaults.nix { }) name
    else
      pkgs.${name};
  library = name != "prowlarr";
  storage = pkgs.callPackage ../../packages/media-storage/package.nix { };
  role = if sync then "library" else name;
  contract = import ../../lib/media-storage.nix role;
  account = if library then "media-${role}" else name;
  port =
    toString
      {
        radarr = 7878;
        sonarr = 8989;
        prowlarr = 9696;
      }
      .${name};
  localUrl = "http://127.0.0.1:${port}";
  dir = "/persist/${name}";
  worker = pkgs.callPackage ../../packages/media-library/package.nix { };
  managers = {
    movies = "media-radarr";
    tv = "media-sonarr";
  };
  template = pkgs.writeText "initial-config.xml" ''
    <Config>
      <BindAddress>127.0.0.1</BindAddress>
      <Port>${port}</Port>
      <AnalyticsEnabled>False</AnalyticsEnabled>
      <UpdateAutomatically>False</UpdateAutomatically>
    </Config>
  '';
  app = offline: {
    wantedBy = [ "multi-user.target" ];
    requires = [ "media-state.service" ];
    after = [ "media-state.service" ];
    unitConfig.ConditionPathExistsGlob = lib.optionalString offline "!" + "/sys/class/net/e*";
    environment = {
      HOME = dir;
      DOTNET_PROCESSOR_COUNT = "1";
    };
    path = [
      pkgs.coreutils
      pkgs.curl
    ]
    ++ lib.optionals sync [
      pkgs.rclone
      pkgs.util-linux
    ];
    serviceConfig =
      (lib.optionalAttrs library contract.serviceConfig)
      // {
        User = account;
        Group = account;
        UMask = if sync then "0077" else "0027";
        Restart = "on-failure";
        RestartSec = 10;
        NoNewPrivileges = true;
        WorkingDirectory = dir;
        ExecStartPre =
          lib.optional (sync && !offline) "+${storage}/bin/media-storage check-service"
          ++ lib.optional (library && !sync && !offline) "+${storage}/bin/media-storage check-client ${name}"
          ++ lib.optional (
            !sync
          ) "${pkgs.coreutils}/bin/cp --no-clobber --no-preserve=mode ${template} ${dir}/config.xml";
        ExecStart =
          if sync then
            "${worker}/bin/media-library ${if offline then "offline" else "run"}"
          else
            "${application}/bin/${
              lib.toUpper (builtins.substring 0 1 name)
            }${builtins.substring 1 (-1) name} -nobrowser -data=${dir}";
      }
      // lib.optionalAttrs sync { RuntimeDirectory = "media-library"; }
      // lib.optionalAttrs (sync && !offline) {
        AmbientCapabilities = [ "CAP_CHOWN" ];
        CapabilityBoundingSet = [ "CAP_CHOWN" ];
        ProtectSystem = "strict";
        ReadWritePaths = [
          dir
          "/data"
        ];
      }
      // lib.optionalAttrs offline {
        InaccessiblePaths = [ "-/data" ];
      };
  };
in
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ./guest-persistence.nix
    ./guest-health.nix
    ./service-tailscale.nix
    (import ./media-enrollment.nix {
      inherit account;
      role = name;
    })
  ]
  ++ lib.optional (library && !sync) (
    import ./jellyfin-notify.nix {
      role = name;
      inherit account;
    }
  )
  ++ lib.optional library (
    import ./library.nix {
      role = name;
      inherit storage;
    }
  );
  boot.isContainer = true;
  system.installer.channel.enable = false;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "${name}-container-image";
    }
  );
  networking.hostName = "";
  networking.firewall = {
    enable = true;
    interfaces.tailscale0.allowedTCPPorts = lib.optional (!sync) 443;
  };
  services.openssh.enable = false;
  users =
    if library then
      contract.accounts
    else
      {
        users.prowlarr = {
          uid = 1903;
          isSystemUser = true;
          group = name;
        };
        groups.prowlarr.gid = 1903;
      };
  environment.systemPackages = [
    pkgs.curl
    pkgs.jq
  ]
  ++ lib.optional library storage
  ++ lib.optionals sync [
    worker
    pkgs.rclone
  ];
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    secondary = sync;
    project = null;
    name = null;
    instanceType = "container";
    guardedServices = [
      "media-state"
      name
      "${name}-offline"
    ];
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:${name}";
    stateDirectory = "/persist/tailscale";
    serve = lib.optionalAttrs (!sync) { "/" = localUrl; };
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
  };
  systemd.sockets = lib.optionalAttrs sync (
    lib.mapAttrs' (
      category: _:
      lib.nameValuePair "media-handoff-${category}" {
        wantedBy = [ "sockets.target" ];
        listenStreams = [ "/run/media-handoff-${category}.sock" ];
        socketConfig = {
          Accept = true;
          SocketUser = account;
          SocketMode = "0600";
        };
      }
    ) managers
  );
  systemd.services =
    lib.optionalAttrs sync (
      lib.mapAttrs' (
        category: manager:
        lib.nameValuePair "media-handoff-${category}@" {
          serviceConfig = {
            User = manager;
            Group = manager;
            StandardInput = "socket";
            StandardOutput = "socket";
            StandardError = "journal";
            ExecStart = "${worker}/bin/media-library handoff ${category}";
            RuntimeMaxSec = 90;
            NoNewPrivileges = true;
            ProtectSystem = "strict";
            ReadWritePaths = [ "/data/${category}/media/${category}" ];
          };
        }
      ) managers
    )
    // {
      media-state.serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = [ "${pkgs.coreutils}/bin/install -d -m 0700 -o ${account} -g ${account} ${dir}" ];
      };
      ${name} = app false;
      "${name}-offline" = app true;
    };
  services.guestHealth = {
    units = [ "media-state" ];
    checks.application =
      if sync then
        [
          "${worker}/bin/media-library"
          "health"
        ]
      else
        [
          "${pkgs.curl}/bin/curl"
          "-fsS"
          "--max-time"
          "5"
          "${localUrl}/ping"
        ];
  };
  system.stateVersion = "26.11";
}
