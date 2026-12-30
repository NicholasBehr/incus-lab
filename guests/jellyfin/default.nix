{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  id = 1907;
  dir = "/persist/jellyfin";
  keys = "/persist/library-reader";
  trial = "/var/cache/jellyfin-trial";
  node = "/dev/dri/renderD128";
  url = "http://127.0.0.1:8096";
  network = pkgs.writeText "network.xml" ''
    <NetworkConfiguration>
      <LocalNetworkAddresses><string>127.0.0.1</string></LocalNetworkAddresses>
      <AutoDiscovery>false</AutoDiscovery>
    </NetworkConfiguration>
  '';
  environment = {
    LIBVA_DRIVER_NAME = "iHD";
    LIBVA_DRIVERS_PATH = "${pkgs.intel-media-driver}/lib/dri";
    ONEVPL_SEARCH_PATH = "${pkgs.vpl-gpu-rt}/lib";
    OCL_ICD_VENDORS = "${pkgs.intel-compute-runtime}/etc/OpenCL/vendors";
    DOTNET_PROCESSOR_COUNT = "2";
  };
  gpu = {
    SupplementaryGroups = [ "render" ];
    DeviceAllow = [ "${node} rw" ];
  };
  codecs = pkgs.callPackage ../../packages/jellyfin-codecs/package.nix { };
  libraryTool = pkgs.callPackage ../../packages/jellyfin-libraries/package.nix { };
  libraries = {
    Movies = {
      type = "movies";
      path = "/data/movies";
    };
    "TV Shows" = {
      type = "tvshows";
      path = "/data/tv";
    };
  };
  installLibraries =
    target:
    lib.mapAttrsToList (
      name: library:
      "${libraryTool}/bin/jellyfin-libraries ${target} ${lib.escapeShellArg name} ${library.type} ${library.path}"
    ) libraries;
  video = "/persist/jellyfin-video";
  installEncoding =
    target: "${pkgs.coreutils}/bin/install -m 0600 ${video}/encoding.xml ${target}/config/encoding.xml";
in
{
  imports = [
    (import ./events.nix libraries)
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/guest-health.nix
    ../../modules/nixos/service-tailscale.nix
    (import ../../modules/nixos/library-reader.nix {
      uid = id;
      gid = id;
      service = "jellyfin";
    })
  ];
  boot.isContainer = true;
  system.installer.channel.enable = false;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "jellyfin-container-image";
    }
  );
  networking.hostName = "";
  networking.firewall.enable = true;
  services.openssh.enable = false;
  users.users.jellyfin.uid = id;
  users.groups.jellyfin.gid = id;
  users.groups.jellyfin-video.gid = 1908;
  users.users.jellyfin-video = {
    uid = 1908;
    isSystemUser = true;
    group = "jellyfin-video";
  };
  environment.systemPackages = [
    codecs
    pkgs.openssh
    pkgs.jellyfin-ffmpeg
    pkgs.libva-utils
    pkgs.curl
  ];
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    guardedServices = [
      "jellyfin-state"
      "jellyfin"
      "jellyfin-trial"
      "jellyfin-video"
      "jellyfin-key"
    ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:jellyfin";
    stateDirectory = "/persist/tailscale";
    serve."/" = url;
  };
  services.guestHealth = {
    units = [
      "jellyfin-state"
      "jellyfin-video"
    ];
    # Jellyfin also returns HTTP 200 while startup checks are degraded.
    checks.application = [
      (toString (
        pkgs.writeShellScript "jellyfin-ready" ''
          set -o pipefail
          ${pkgs.curl}/bin/curl -fsS --max-time 5 ${url}/health | ${pkgs.gnugrep}/bin/grep -Fx Healthy
        ''
      ))
    ];
  };
  services.jellyfin = {
    enable = true;
    dataDir = dir;
    logDir = "/var/log/jellyfin";
    hardwareAcceleration = {
      enable = true;
      type = "qsv";
      device = node;
    };
  };

  # Only create state after guest-state has verified the mounted volume.
  systemd.tmpfiles.settings.jellyfinDirs = lib.mkForce { };
  systemd.services.jellyfin-state = {
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = [
        "${pkgs.coreutils}/bin/install -d -m 0700 ${keys}"
        "${pkgs.coreutils}/bin/install -d -m 0755 -o jellyfin-video -g jellyfin-video ${video}"
        "${pkgs.coreutils}/bin/install -d -m 0700 -o jellyfin -g jellyfin ${dir} ${dir}/config /var/log/jellyfin /var/cache/jellyfin"
      ];
    };
  };
  systemd.services.jellyfin-key = {
    requires = [ "jellyfin-state.service" ];
    after = [ "jellyfin-state.service" ];
    unitConfig.ConditionPathExists = "!${keys}/identity";
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${pkgs.openssh}/bin/ssh-keygen -q -t ed25519 -N '' -f ${keys}/identity";
    };
  };
  systemd.services.jellyfin-video = {
    inherit environment;
    requires = [ "jellyfin-state.service" ];
    after = [ "jellyfin-state.service" ];
    path = [
      pkgs.jellyfin-ffmpeg
      pkgs.coreutils
      pkgs.jq
    ];
    serviceConfig = gpu // {
      Type = "oneshot";
      RemainAfterExit = true;
      User = "jellyfin-video";
      WorkingDirectory = video;
      UMask = "0022";
      TimeoutStartSec = 120;
      ExecStart = [
        "+${codecs}/bin/jellyfin-codecs check-device"
        "${codecs}/bin/jellyfin-codecs probe ${codecs}/share/clips"
      ];
    };
  };
  systemd.services.jellyfin = {
    # Replace the upstream static encoding.xml writer with the verified policy.
    preStart = lib.mkForce "";
    inherit environment;
    requires = [
      "jellyfin-state.service"
      "jellyfin-video.service"
    ];
    after = [
      "jellyfin-state.service"
      "jellyfin-video.service"
    ];
    unitConfig = {
      ConditionPathExistsGlob = "/sys/class/net/e*";
      ConditionPathExists = "${keys}/known_hosts";
      AssertPathExists = node;
    };
    serviceConfig = {
      inherit (gpu) SupplementaryGroups;
      PrivateUsers = lib.mkForce false;
      CacheDirectory = "jellyfin";
      ExecStartPre = lib.mkAfter (
        [
          (installEncoding dir)
          "${pkgs.coreutils}/bin/install -m 0600 ${network} ${dir}/config/network.xml"
        ]
        ++ installLibraries dir
      );
      TimeoutSec = lib.mkForce 90;
    };
  };
  systemd.services.service-tailscale-serve = {
    unitConfig.ConditionPathExists = "${keys}/known_hosts";
    after = [ "jellyfin.service" ];
    requires = [ "jellyfin.service" ];
  };
  # A fenced boot must exercise migrations without scanning a missing library
  # into the live database. The same private trial permits initial enrollment.
  systemd.services.jellyfin-trial = {
    wantedBy = [ "multi-user.target" ];
    after = [
      "jellyfin-key.service"
      "jellyfin-video.service"
    ];
    requires = [
      "jellyfin-key.service"
      "jellyfin-video.service"
    ];
    unitConfig = {
      ConditionPathExistsGlob = "|!/sys/class/net/e*";
      ConditionPathExists = "|!${keys}/known_hosts";
    };
    serviceConfig = {
      User = "jellyfin";
      Group = "jellyfin";
      UMask = "0077";
      CacheDirectory = "jellyfin-trial";
      CacheDirectoryMode = "0700";
      ReadOnlyPaths = [ dir ];
      NoNewPrivileges = true;
      ExecStartPre = lib.mkAfter (
        [
          "${pkgs.coreutils}/bin/rm -rf ${trial}/state"
          "${pkgs.coreutils}/bin/cp -a ${dir} ${trial}/state"
          (installEncoding "${trial}/state")
          "${pkgs.coreutils}/bin/install -m 0600 ${network} ${trial}/state/config/network.xml"
        ]
        ++ installLibraries "${trial}/state"
      );
      ExecStart = "${lib.getExe pkgs.jellyfin} --datadir ${trial}/state --cachedir ${trial}/cache";
    };
  };
  system.stateVersion = "26.11";
}
