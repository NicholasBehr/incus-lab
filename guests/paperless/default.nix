{ package }:
{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  app = config.services.paperless.package;
  appServices = [
    "paperless-scheduler"
    "paperless-task-queue"
    "paperless-consumer"
    "paperless-web"
  ];
  stateServices = appServices ++ [
    # The NixOS generator loads the environment file created by paperless-state.
    "paperless-secret-key"
    "postgresql"
    "redis-paperless"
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
  # Service roots are promoted as pinned artifacts, rather than rebuilt from a
  # mutable channel inside the guest.
  system.installer.channel.enable = false;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "paperless-container-image";
    }
  );
  networking.hostName = "";
  time.timeZone = "Europe/Berlin";
  environment.systemPackages = [
    pkgs.curl
    pkgs.jq
    pkgs.fontconfig
    app
  ];
  fonts.packages = [ pkgs.dejavu_fonts ];
  services.openssh.enable = false;
  networking.firewall = {
    enable = true;
    interfaces.tailscale0.allowedTCPPorts = [ 443 ];
  };
  services.guestHealth = {
    units = [
      "paperless-web"
      "paperless-task-queue"
      "paperless-consumer"
      "paperless-scheduler"
      "postgresql"
      "redis-paperless"
      "tika"
      "gotenberg"
    ];
    checks = {
      application = [
        "${pkgs.curl}/bin/curl"
        "--max-time"
        "10"
        "--fail"
        "--silent"
        "--output"
        "/dev/null"
        "http://127.0.0.1:8000/"
      ];
      gotenberg-http = [
        "${pkgs.curl}/bin/curl"
        "--max-time"
        "10"
        "--fail"
        "--silent"
        "--output"
        "/dev/null"
        "http://127.0.0.1:3000/health"
      ];
      tika-http = [
        "${pkgs.curl}/bin/curl"
        "--max-time"
        "10"
        "--fail"
        "--silent"
        "--output"
        "/dev/null"
        "http://127.0.0.1:9998/version"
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
    guardedServices = stateServices ++ [
      "paperless-state"
    ];
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:paperless";
    stateDirectory = "/persist/tailscale";
    serve."/" = "http://127.0.0.1:8000";
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
  };

  services.paperless = {
    enable = true;
    inherit package;
    address = "127.0.0.1";
    port = 8000;
    dataDir = "/persist/paperless";
    mediaDir = "/data/media";
    consumptionDir = "/data/consume";
    consumptionDirIsPublic = false;
    environmentFile = "/persist/secrets/paperless.env";
    database.createLocally = true;
    configureTika = true;
    settings = {
      PAPERLESS_OCR_LANGUAGE = "deu+eng";
      PAPERLESS_OCR_MODE = "auto";
      PAPERLESS_OCR_CLEAN = "clean";
      PAPERLESS_OCR_OUTPUT_TYPE = "pdfa";
      PAPERLESS_ARCHIVE_FILE_GENERATION = "auto";
      PAPERLESS_SEARCH_LANGUAGE = "de";
      PAPERLESS_DATE_PARSER_LANGUAGES = "de+en";
      PAPERLESS_TASK_WORKERS = 1;
      PAPERLESS_THREADS_PER_WORKER = 2;
      PAPERLESS_EMAIL_TASK_CRON = "disable";
      PAPERLESS_AI_ENABLED = false;
      # v3 no longer uses NLTK. Avoid the older NixOS module's NLTK path.
      PAPERLESS_ENABLE_NLTK = false;
      PAPERLESS_PROXY_SSL_HEADER = [
        "HTTP_X_FORWARDED_PROTO"
        "https"
      ];
      PAPERLESS_CONSUMER_DELETE_DUPLICATES = false;
      PAPERLESS_CONSUMER_IGNORE_PATTERNS = [
        "^\\.DS_Store$"
        "(?i)^desktop\\.ini$"
        "(?i)\\.(part|tmp|eml|msg)$"
      ];
    };
  };
  services.postgresql = {
    package = pkgs.postgresql_19;
    dataDir = "/persist/postgresql/19";
    enableTCPIP = false;
    settings.listen_addresses = lib.mkForce "";
  };
  # Persist broker queues as well as document/database state. Redis still uses
  # a Unix socket; its generated config on the root is declarative.
  services.redis.servers.paperless.settings = {
    dir = lib.mkForce "/persist/redis";
    appendonly = true;
    appendfsync = "everysec";
  };
  users.users.redis-paperless.uid = 33801;
  users.groups.redis-paperless.gid = 33801;
  services.tika = {
    package = pkgs.callPackage ./tika.nix { };
    listenAddress = "127.0.0.1";
    enableOcr = lib.mkForce false;
    configFile = pkgs.writeText "paperless-tika.json" (
      builtins.toJSON {
        pipes = {
          numClients = 1;
          forkedJvmArgs = [ "-Xmx512m" ];
        };
        "parse-context"."timeout-limits" = {
          totalTaskTimeoutMillis = 300000;
          progressTimeoutMillis = 30000;
        };
      }
    );
  };
  services.gotenberg = {
    bindIP = "127.0.0.1";
    chromium.disableRoutes = true;
    downloadFrom.disable = true;
    libreoffice.maxQueueSize = 4;
  };

  systemd.services = lib.mkMerge [
    (lib.genAttrs stateServices (_: {
      requires = [ "paperless-state.service" ];
      after = [ "paperless-state.service" ];
    }))
    (lib.genAttrs appServices (_: {
      serviceConfig.EnvironmentFile = lib.mkAfter [ "-/run/paperless-url.env" ];
    }))
    {
      # Requires would propagate the web restart back to Serve during its own
      # startup. The synchronous restart below still gates Serve on success.
      service-tailscale-serve.wants = [ "paperless-web.service" ];
      service-tailscale-serve.after = [ "paperless-web.service" ];
      service-tailscale-serve.preStart = ''
        fqdn=$(${config.services.tailscale.package}/bin/tailscale status --json | ${pkgs.jq}/bin/jq -er '.Self.DNSName | rtrimstr(".") | select(length > 0)')
        printf 'PAPERLESS_URL=https://%s\nPAPERLESS_ALLOWED_HOSTS=%s,localhost,127.0.0.1\nPAPERLESS_CSRF_TRUSTED_ORIGINS=https://%s\n' "$fqdn" "$fqdn" "$fqdn" > /run/paperless-url.env
        ${pkgs.systemd}/bin/systemctl restart paperless-web.service
        # Granian reports active before Django accepts requests. Probe with
        # the same host and scheme as Serve before configuring the route.
        ${pkgs.curl}/bin/curl --fail --silent --output /dev/null \
          --retry 20 --retry-connrefused --retry-delay 1 --retry-max-time 25 --max-time 5 \
          -H "Host: $fqdn" -H 'X-Forwarded-Proto: https' http://127.0.0.1:8000/ || {
            echo "Paperless did not become ready for the tailnet URL" >&2
            exit 1
          }
      '';
      tika.environment.JAVA_TOOL_OPTIONS = "-Xmx512m";
      paperless-state = {
        description = "Prepare guarded Paperless state and signing secret";
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          UMask = "0077";
        };
        path = [
          pkgs.coreutils
          pkgs.openssl
        ];
        script = ''
          install -d -m 0700 -o paperless -g paperless /persist/paperless /persist/paperless/index /data/media /data/consume
          install -d -m 0700 -o postgres -g postgres /persist/postgresql /persist/postgresql/19
          install -d -m 0700 -o redis-paperless -g redis-paperless /persist/redis
          install -d -m 0750 -o root -g paperless /persist/secrets
          if [ ! -e /persist/secrets/paperless.env ]; then
            key=$(openssl rand -hex 32)
            printf 'PAPERLESS_SECRET_KEY=%s\n' "$key" > /persist/secrets/paperless.env.new
            chown root:paperless /persist/secrets/paperless.env.new
            chmod 0640 /persist/secrets/paperless.env.new
            mv /persist/secrets/paperless.env.new /persist/secrets/paperless.env
          fi
          test -s /persist/secrets/paperless.env
        '';
      };
      redis-paperless.serviceConfig.ReadWritePaths = [ "/persist/redis" ];
      # Use Granian from the release's locked Python environment. The wrappers
      # provide its dependencies; the shared secret comes from EnvironmentFile.
      paperless-web = {
        serviceConfig.ExecStart = lib.mkForce "${app}/bin/granian --interface asginl --ws paperless.asgi:application";
        environment.PYTHONPATH = lib.mkForce "${app}/lib/paperless-ngx/src";
      };
      # Match upstream's init-search-index step after database migrations and
      # before the web server, consumer or workers can open an outdated index.
      paperless-scheduler.preStart = lib.mkAfter ''
        ${app}/bin/paperless-ngx document_index reindex --if-needed --no-progress-bar
      '';
      paperless-task-queue = {
        wants = [
          "tika.service"
          "gotenberg.service"
        ];
        after = [
          "tika.service"
          "gotenberg.service"
        ];
      };
      tika.serviceConfig = {
        Restart = "on-failure";
        RestartSec = "5s";
      };
      gotenberg.serviceConfig = {
        Restart = "on-failure";
        RestartSec = "5s";
      };
    }
  ];
  system.stateVersion = "26.11";
}
