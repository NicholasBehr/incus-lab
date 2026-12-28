{ package }:
{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  clients = [
    "immich-server"
    "immich-machine-learning"
    "postgresql"
    "postgresql-setup"
    "redis-immich"
  ];
  localUrl = "http://127.0.0.1:2283";
  renderNode = "/dev/dri/renderD128";
  probe = name: runtimeInputs: text: [
    (lib.getExe (pkgs.writeShellApplication { inherit name runtimeInputs text; }))
  ];
in
{
  imports = [
    ../../modules/nixos/service-data.nix
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/guest-health.nix
    ../../modules/nixos/service-tailscale.nix
  ];
  boot.isContainer = true;
  system.installer.channel.enable = false;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "immich-container-image";
    }
  );
  networking.hostName = "";
  time.timeZone = "Europe/Zurich";
  environment.systemPackages = [
    (pkgs.writeShellScriptBin "immich-health" ''
      /run/current-system/sw/bin/guest-health && ${pkgs.coreutils}/bin/df -h /persist /data
    '')
    pkgs.curl
    pkgs.jq
  ];
  services.openssh.enable = false;
  networking.firewall = {
    enable = true;
    interfaces.tailscale0.allowedTCPPorts = [ 443 ];
  };
  services.guestHealth = {
    units = [
      "postgresql"
      "redis-immich"
      "immich-server"
    ];
    checks = {
      database =
        probe "immich-database" [ pkgs.coreutils pkgs.util-linux pkgs.postgresql_19 pkgs.gnugrep ]
          ''
            timeout 5 runuser -u immich -- psql -XAt -d immich -c "SELECT extname FROM pg_extension WHERE extname = 'vchord'" | grep -qx vchord
          '';
      queue = probe "immich-queue" [ pkgs.coreutils pkgs.redis pkgs.gnugrep ] ''
        persistence=$(timeout 5 redis-cli -s ${config.services.redis.servers.immich.unixSocket} info persistence | tr -d '\r')
        grep -qx 'aof_enabled:1' <<< "$persistence"
        grep -qx 'aof_last_write_status:ok' <<< "$persistence"
      '';
      application = probe "immich-api" [ pkgs.curl pkgs.jq ] ''
        curl -fsS --max-time 10 ${localUrl}/api/server/ping | jq -e '.res == "pong"'
      '';
    };
    optionalChecks = {
      machine-learning = [
        "${pkgs.curl}/bin/curl"
        "-fsS"
        "--max-time"
        "5"
        "http://127.0.0.1:3003/ping"
      ];
    };
  };
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    secondary = true;
    guardedServices = clients ++ [ "immich-state" ];
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:immich";
    stateDirectory = "/persist/tailscale";
    serve."/" = localUrl;
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
  };
  users.users.immich.uid = 33810;
  users.groups.immich.gid = 33810;
  users.users.redis-immich.uid = 33811;
  users.groups.redis-immich.gid = 33811;
  services.postgresql = {
    package = pkgs.postgresql_19;
    dataDir = "/persist/postgresql/19";
    enableTCPIP = false;
    settings.listen_addresses = lib.mkForce "";
  };
  services.redis.servers.immich.settings = {
    dir = lib.mkForce "/persist/redis";
    appendonly = true;
    appendfsync = "everysec";
  };
  services.immich = {
    enable = true;
    inherit package;
    host = "127.0.0.1";
    mediaLocation = "/data/immich";
    environment = {
      LIBVA_DRIVER_NAME = "iHD";
      LIBVA_DRIVERS_PATH = "${pkgs.intel-media-driver}/lib/dri";
      ONEVPL_SEARCH_PATH = "${pkgs.vpl-gpu-rt}/lib";
      IMMICH_MACHINE_LEARNING_URL = lib.mkForce "http://127.0.0.1:3003";
      IMMICH_TRUSTED_PROXIES = "127.0.0.1";
      VIPS_CONCURRENCY = "2";
      RAYON_NUM_THREADS = "2";
    };
    machine-learning.environment = {
      IMMICH_HOST = lib.mkForce "127.0.0.1";
      IMMICH_CPU_ONLY = "1";
      GUNICORN_CMD_ARGS = "--no-control-socket";
      MACHINE_LEARNING_REQUEST_THREADS = "1";
      MACHINE_LEARNING_MODEL_INTRA_OP_THREADS = "2";
      MACHINE_LEARNING_MODEL_INTER_OP_THREADS = "1";
      OPENBLAS_NUM_THREADS = "1";
    };
    # Immich 4 locks only these keys. Accounts and library settings stay editable.
    settings = {
      passwordLogin.enabled = true;
      oauth.enabled = false;
      logging.level = "log";
      backup.database.enabled = false;
      ffmpeg = {
        threads = 2;
        accel = "qsv";
        accelDecode = true;
        preferredHwDevice = renderNode;
      };
      job =
        lib.genAttrs
          [ "thumbnailGeneration" "videoConversion" "faceDetection" "smartSearch" "metadataExtraction" "ocr" ]
          (_: {
            concurrency = 1;
          });
      machineLearning = {
        enabled = true;
        clip.enabled = true;
        duplicateDetection.enabled = true;
        facialRecognition.enabled = true;
      };
    };
  };
  # Only the guarded state service may prepare media directories.
  systemd.tmpfiles.settings.immich = lib.mkForce { };
  systemd.services = lib.mkMerge [
    (lib.genAttrs clients (_: {
      requires = [ "immich-state.service" ];
      after = [ "immich-state.service" ];
    }))
    {
      immich-state = {
        description = "Prepare guarded Immich directories";
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        path = [ pkgs.coreutils ];
        script = ''
          install -d -m 0700 -o postgres -g postgres /persist/postgresql /persist/postgresql/19
          install -d -m 0700 -o redis-immich -g redis-immich /persist/redis
          install -d -m 0700 -o immich -g immich /data/immich
          # Allow the same image to run in a disposable lab without hardware.
          : > /run/immich-video.env
          if ! test -c ${renderNode} && /run/current-system/sw/bin/guest-state identity | ${pkgs.jq}/bin/jq -e '.project == "test"' >/dev/null; then
            echo "Test guest without render node, using software video transcoding" >&2
            echo IMMICH_CONFIG_FFMPEG_ACCEL=disabled > /run/immich-video.env
          fi
        '';
      };
      redis-immich.serviceConfig.ReadWritePaths = [ "/persist/redis" ];
      # A fresh root has no models. Avoid running queued jobs before DHCP
      # has installed DNS or the local inference worker has opened its socket.
      immich-machine-learning = {
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        postStart = ''
          ${pkgs.curl}/bin/curl -fsS --retry 12 --retry-connrefused --retry-delay 1 --max-time 2 \
            http://127.0.0.1:3003/ping >/dev/null
        '';
      };
      immich-server = {
        after = [
          "redis-immich.service"
          "immich-machine-learning.service"
          "network-online.target"
        ];
        wants = [
          "redis-immich.service"
          "immich-machine-learning.service"
          "network-online.target"
        ];
        serviceConfig = {
          EnvironmentFile = "/run/immich-video.env";
          SupplementaryGroups = [ "render" ];
          # Preserve PrivateDevices for both units. Only the server needs DRM.
          BindPaths = [ "-${renderNode}" ];
          DeviceAllow = [ "${renderNode} rw" ];
        };
        preStart = lib.mkAfter ''
          if [ "''${IMMICH_CONFIG_FFMPEG_ACCEL:-qsv}" = qsv ]; then
            ${pkgs.coreutils}/bin/timeout 15 ${pkgs.jellyfin-ffmpeg}/bin/ffmpeg -nostdin -loglevel error \
              -init_hw_device qsv=hw,child_device=${renderNode} -filter_hw_device hw \
              -f lavfi -i color=size=320x240 -vf format=nv12,hwupload=extra_hw_frames=16 \
              -frames:v 1 -c:v h264_qsv -f null -
          fi
        '';
      };
      service-tailscale-serve = {
        wants = [ "immich-server.service" ];
        after = [ "immich-server.service" ];
        # The operator creates the administrator locally before enrollment.
        preStart = ''
          ${pkgs.curl}/bin/curl -fsS --retry 12 --retry-connrefused --retry-delay 2 --max-time 5 ${localUrl}/api/server/config \
            | ${pkgs.jq}/bin/jq -e '.isInitialized == true'
        '';
      };
    }
  ];
  system.stateVersion = "26.11";
}
