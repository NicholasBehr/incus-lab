{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  nextcloudHome = "/run/nextcloud";
  persistentConfig = "/persist/nextcloud/config/config.php";
  nextcloudData = "/data/nextcloud";
  hostFile = "/run/nextcloud-identity/fqdn";
  nextcloudPort = 8080;
  officePort = 8081;
  officePath = "/office";
  localNextcloud = "http://127.0.0.1:${toString nextcloudPort}";
  localOffice = "http://127.0.0.1:${toString officePort}";
  probe = name: url: predicate: [
    (lib.getExe (
      pkgs.writeShellApplication {
        inherit name;
        runtimeInputs = [
          pkgs.curl
          pkgs.jq
        ];
        text = ''
          curl -fsS --max-time 10 ${lib.escapeShellArg url} | jq -e ${lib.escapeShellArg predicate}
        '';
      }
    ))
  ];
  guarded = [
    "nextcloud-state"
    "nextcloud-setup"
    "nextcloud-cron"
    "nextcloud-update-db"
    "phpfpm-nextcloud"
    "postgresql"
    "redis-nextcloud"
    "nginx"
  ];
  runtimeConfig = pkgs.writeText "nextcloud-service.config.php" ''
    <?php
    $fqdn = is_readable('${hostFile}') ? trim(file_get_contents('${hostFile}')) : "";
    $CONFIG = [
        'trusted_domains' => ['127.0.0.1', 'localhost'],
        'eurooffice' => [
            'DocumentServerInternalUrl' => '${localOffice}/',
            'StorageUrl' => '${localNextcloud}/',
            'jwt_secret' => trim(file_get_contents('/persist/nextcloud-office-jwt')),
        ],
    ];
    if ($fqdn !== "") {
        $CONFIG['trusted_domains'][] = $fqdn;
        $CONFIG['overwritehost'] = $fqdn;
        $CONFIG['overwriteprotocol'] = 'https';
        $CONFIG['overwrite.cli.url'] = 'https://' . $fqdn;
        $CONFIG['eurooffice']['DocumentServerUrl'] = 'https://' . $fqdn . '${officePath}/';
    }
  '';
in
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/guest-health.nix
    ../../modules/nixos/service-tailscale.nix
    (import ./office.nix { inherit officePath officePort nextcloudPort; })
  ];

  boot.isContainer = true;
  system.installer.channel.enable = false;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "nextcloud-container-image";
    }
  );
  networking.hostName = "";
  networking.firewall.enable = true;
  services.openssh.enable = false;
  environment.systemPackages = [
    pkgs.curl
    pkgs.jq
    (pkgs.writeShellScriptBin "nextcloud-health" "exec /run/current-system/sw/bin/guest-health")
  ];

  services.guestHealth = {
    units = [
      "nginx"
      "phpfpm-nextcloud"
      "postgresql"
      "redis-nextcloud"
      "redis-nextcloud-office"
      "rabbitmq"
      "nextcloud-office-docservice"
      "nextcloud-office-converter"
      "nextcloud-office-drain"
    ];
    checks = {
      application =
        probe "nextcloud-status" "${localNextcloud}/status.php"
          ".installed and (.maintenance | not)";
      office = probe "nextcloud-office-health" "${localOffice}/healthcheck" ". == true";
      office-proxy =
        probe "nextcloud-office-proxy-health" "${localNextcloud}${officePath}/healthcheck"
          ". == true";
    };
  };
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    secondary = true;
    guardedServices = guarded;
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:nextcloud";
    stateDirectory = "/persist/tailscale";
    serve."/" = localNextcloud;
    upstreamServices = [
      "nginx.service"
      "phpfpm-nextcloud.service"
      "nextcloud-office-docservice.service"
    ];
  };
  services.serviceEnrollment = {
    project = null;
    service = null;
    instanceType = "container";
  };

  services.nextcloud = {
    enable = true;
    package = pkgs.nextcloud35;
    hostName = "localhost";
    home = nextcloudHome;
    https = true;
    config.dbtype = "pgsql";
    database.createLocally = true;
    configureRedis = true;
    # The FastCGI backend otherwise writes empty files for streamed WebDAV PUTs
    # that arrive without Content-Length.
    nginx.enableFastcgiRequestBuffering = true;
    extraApps = {
      inherit (pkgs.nextcloud35Packages.apps) eurooffice;
    };
    phpOptions."opcache.interned_strings_buffer" = "32";
    poolSettings = {
      pm = "ondemand";
      "pm.max_children" = 8;
      "pm.process_idle_timeout" = "20s";
      "pm.max_requests" = 500;
    };
    settings = {
      datadirectory = nextcloudData;
      log_type = "errorlog";
      maintenance_window_start = 2; # UTC, after the scheduled backup start in Zurich.
      trusted_proxies = [ "127.0.0.1" ];
      "simpleSignUpLink.shown" = false;
    };
  };
  services.nginx.virtualHosts.localhost = {
    default = true;
    listen = [
      {
        addr = "127.0.0.1";
        port = nextcloudPort;
      }
    ];
    locations."= ${officePath}".extraConfig = ''
      absolute_redirect off;
      return 308 ${officePath}/;
    '';
    locations."^~ ${officePath}/" = {
      proxyPass = "${localOffice}/";
      proxyWebsockets = true;
      extraConfig = ''
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Prefix ${officePath};
        proxy_set_header Cookie "";
        proxy_read_timeout 300s;
      '';
    };
  };
  services.postgresql = {
    package = pkgs.postgresql_19;
    dataDir = "/persist/postgresql/19";
    enableTCPIP = false;
    settings.listen_addresses = lib.mkForce "";
  };
  users.users.nextcloud.uid = 33803;
  users.groups.nextcloud.gid = 33803;

  systemd.services = {
    nextcloud-state = {
      description = "Prepare guarded Nextcloud paths";
      after = [ "systemd-tmpfiles-setup.service" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      path = [ pkgs.coreutils ];
      script = ''
        install -d -m 0750 -o nextcloud -g nextcloud /persist/nextcloud /persist/nextcloud/config
        install -d -m 0750 -o nextcloud -g nextcloud ${nextcloudData}
        install -d -m 0700 -o postgres -g postgres /persist/postgresql /persist/postgresql/19
        # Keep the NixOS module's tmpfiles writes on /run. Link the application
        # config only after validating the canonical persistence mounts.
        if [ ! -e ${persistentConfig} ]; then
          install -m 0640 -o nextcloud -g nextcloud /dev/null ${persistentConfig}
        fi
        ln -sfnT ${persistentConfig} ${nextcloudHome}/config/config.php
        ln -sfnT ${runtimeConfig} ${nextcloudHome}/config/zz-service.config.php
        # The installer receives <home>/data explicitly. Direct its first-boot
        # writes to the same data volume used by subsequent requests.
        if [ ! -L ${nextcloudHome}/data ]; then
          rmdir ${nextcloudHome}/data
          ln -sT ${nextcloudData} ${nextcloudHome}/data
        fi
        test "$(readlink ${nextcloudHome}/data)" = ${nextcloudData}
      '';
    };
    postgresql = {
      requires = [ "nextcloud-state.service" ];
      after = [ "nextcloud-state.service" ];
    };
    # Keep numeric storage IDs and filecache references when changing the
    # data directory. A uniqueness conflict aborts the isolated trial.
    nextcloud-setup = {
      serviceConfig.ExecStartPre = lib.mkAfter [
        "${config.services.postgresql.package}/bin/psql -X -v ON_ERROR_STOP=1 -d nextcloud -f ${./storage-path.sql}"
      ];
      requires = [
        "nextcloud-state.service"
        "nextcloud-office-state.service"
      ];
      after = [
        "nextcloud-state.service"
        "nextcloud-office-state.service"
      ];
    };
    phpfpm-nextcloud = {
      requires = [ "nextcloud-setup.service" ];
      after = [ "nextcloud-setup.service" ];
    };
    nextcloud-cron.requires = [ "nextcloud-setup.service" ];
    nextcloud-update-db.requires = [ "nextcloud-setup.service" ];
    service-tailscale-serve = {
      serviceConfig.RuntimeDirectory = "nextcloud-identity";
      preStart = ''
        fqdn=$(${config.services.tailscale.package}/bin/tailscale status --json | ${pkgs.jq}/bin/jq -er '
          .Self.DNSName | rtrimstr(".") | select(test("^[a-z0-9-]+\\.[a-z0-9.-]+\\.ts\\.net$"))')
        printf '%s\n' "$fqdn" > ${hostFile}.new
        mv -T ${hostFile}.new ${hostFile}
        ${lib.getExe pkgs.curl} -fsS --retry 10 --retry-all-errors --retry-delay 1 \
          --retry-max-time 12 --max-time 4 -H "Host: $fqdn" ${localNextcloud}/status.php |
          ${lib.getExe pkgs.jq} -e '.installed and (.maintenance | not)' >/dev/null
        ${lib.getExe pkgs.curl} -fsS --retry 10 --retry-all-errors --retry-delay 1 \
          --retry-max-time 12 --max-time 4 ${localOffice}/healthcheck |
          ${lib.getExe pkgs.jq} -e '. == true' >/dev/null
      '';
    };
  };

  system.stateVersion = "26.11";
}
