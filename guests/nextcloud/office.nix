{
  officePath,
  officePort,
  nextcloudPort,
}:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  package = pkgs.callPackage ./office-package.nix { };
  directory = "${package}/share/documentserver";
  upstreamConfig = "${package}/share/config";
  serviceUser = "nextcloud-office";
  uid = 33804;
  state = "/persist/nextcloud-office";
  rabbitData = "/persist/rabbitmq";
  runtime = "/run/nextcloud-office";
  redisPort = 6380;
  docservicePort = 8000;
  guarded = [
    "nextcloud-office-state"
    "nextcloud-office-schema"
    "nextcloud-office-docservice"
    "nextcloud-office-converter"
    "nextcloud-office-drain"
    "rabbitmq"
    "redis-nextcloud-office"
  ];
  dependencies = [
    "nextcloud-office-state.service"
    "nextcloud-office-schema.service"
    "rabbitmq.service"
    "redis-nextcloud-office.service"
    "nftables.service"
  ];
  assetLocations = pkgs.runCommand "nextcloud-office-nginx-locations.conf" { } ''
    sed \
      -e 's@/var/www/nextcloud-office/documentserver@${directory}@g' \
      -e 's@/var/lib/nextcloud-office/documentserver/App_Data@${state}/App_Data@g' \
      -e 's@http://docservice@http://127.0.0.1:${toString docservicePort}@g' \
      -e '/allow 127\.0\.0\.1;/d' \
      -e 's/\$cache_tag/${package.cacheTag}/g' \
      ${upstreamConfig}/nginx/includes/ds-docservice.conf > "$out"
  '';
  officeUnit = name: folder: {
    description = "Nextcloud Office ${name}";
    wantedBy = [ "multi-user.target" ];
    requires = dependencies;
    after = dependencies;
    bindsTo = [ "nftables.service" ];
    environment = {
      APPLICATION_NAME = "Nextcloud Office";
      NODE_ENV = "production-linux";
      NODE_CONFIG_DIR = runtime;
      NODE_DISABLE_COLORS = "1";
      PKG_NATIVE_CACHE_PATH = "/tmp/nextcloud-office-native";
      LD_LIBRARY_PATH =
        lib.makeLibraryPath [
          pkgs.stdenv.cc.cc.lib
          pkgs.stdenv.cc.cc.libgcc
        ]
        + ":${directory}/server/FileConverter/bin";
      NODE_EXTRA_CA_CERTS = config.security.pki.caBundle;
    };
    serviceConfig = {
      User = serviceUser;
      Group = serviceUser;
      WorkingDirectory = "${directory}/server/${folder}";
      ExecStart = "${directory}/server/${folder}/${name}";
      Restart = "on-failure";
      RestartSec = "5s";
      NoNewPrivileges = true;
      PrivateTmp = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      ReadWritePaths = [ state ];
      UMask = "0027";
    };
  };
in
{
  services.incusGuestPersistence.guardedServices = guarded;
  users.users.${serviceUser} = {
    inherit uid;
    group = serviceUser;
    isSystemUser = true;
  };
  users.groups.${serviceUser} = {
    gid = uid;
    # The converter renames signed downloads from a private work directory.
    # Their group remains the converter's group after moving into the cache.
    members = [ config.services.nginx.user ];
  };
  users.users.rabbitmq.createHome = lib.mkForce false;
  services.postgresql.ensureDatabases = [ serviceUser ];
  services.postgresql.ensureUsers = [
    {
      name = serviceUser;
      ensureDBOwnership = true;
    }
  ];
  services.redis.servers.nextcloud-office = {
    enable = true;
    bind = "127.0.0.1";
    port = redisPort;
  };
  services.rabbitmq = {
    enable = true;
    listenAddress = "127.0.0.1";
    dataDir = rabbitData;
    configItems = {
      "default_user" = serviceUser;
      "default_pass" = "$(OFFICE_RABBIT_PASSWORD)";
      "distribution.listener.interface" = "127.0.0.1";
    };
  };
  services.epmd.listenStream = "127.0.0.1:4369";
  # The editor needs to fetch files and deliver callbacks through loopback.
  # Restrict connections by service UID even with private addresses enabled in
  # the editor. Existing connections include responses to the local proxy.
  networking.nftables = {
    enable = true;
    tables.nextcloud-office = {
      family = "inet";
      content = ''
        chain office_input {
          type filter hook input priority -5; policy accept;
          iifname "lo" ip daddr 127.0.0.1 tcp dport ${toString docservicePort} accept
          tcp dport ${toString docservicePort} reject
        }
        chain office_output {
          type filter hook output priority filter; policy accept;
          meta skuid ${toString uid} ct state established,related accept
          meta skuid ${toString uid} ip daddr 127.0.0.1 tcp dport { ${toString nextcloudPort}, ${toString redisPort}, 5672 } accept
          meta skuid ${toString uid} reject
        }
      '';
    };
  };
  services.nginx = {
    # The cache-signing key is loaded from a guarded runtime include.
    validateConfigFile = false;
    appendHttpConfig = ''
      map $http_upgrade $office_connection {
        default upgrade;
        "" close;
      }
      map $host $the_scheme {
        127.0.0.1 http;
        default https;
      }
      map $http_x_forwarded_prefix $the_prefix {
        default "";
        ${officePath} ${officePath};
      }
    '';
    virtualHosts.nextcloud-office = {
      default = true;
      listen = [
        {
          addr = "127.0.0.1";
          port = officePort;
        }
      ];
      extraConfig = ''
        include ${runtime}/secure-link.conf;
        set $the_host $http_host;
        client_max_body_size 100m;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Host $http_host;
        proxy_set_header X-Forwarded-Prefix $the_prefix;
        proxy_set_header X-Forwarded-Proto $the_scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $office_connection;
        proxy_set_header Cookie "";
        include ${assetLocations};
      '';
    };
  };

  systemd.services = {
    nginx = {
      requires = [ "nextcloud-office-state.service" ];
      after = [ "nextcloud-office-state.service" ];
    };
    rabbitmq = {
      requires = [ "nextcloud-office-state.service" ];
      after = [ "nextcloud-office-state.service" ];
      environment.RABBITMQ_NODENAME = "rabbit@localhost";
      serviceConfig.EnvironmentFile = "${runtime}/rabbitmq.env";
    };
    nextcloud-office-state = {
      description = "Prepare guarded Nextcloud Office state and runtime configuration";
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        RuntimeDirectory = "nextcloud-office";
        UMask = "0077";
      };
      path = [
        pkgs.coreutils
        pkgs.jq
        pkgs.openssl
      ];
      script = ''
        install -d -m 2750 -o ${serviceUser} -g ${config.services.nginx.group} ${state} ${state}/App_Data
        install -d -m 0700 -o rabbitmq -g rabbitmq ${rabbitData}
        for key in jwt secure-link rabbitmq; do
          secret="/persist/nextcloud-office-$key"
          if [ ! -e "$secret" ]; then
            openssl rand -hex 32 > "$secret.new"
            mv -T "$secret.new" "$secret"
          fi
          grep -Eq '^[0-9a-f]{64}$' "$secret"
        done
        chown root:nextcloud /persist/nextcloud-office-jwt
        chmod 0640 /persist/nextcloud-office-jwt

        printf 'set $secure_link_secret "%s";\n' "$(cat /persist/nextcloud-office-secure-link)" > ${runtime}/secure-link.conf
        chown root:${config.services.nginx.group} ${runtime}/secure-link.conf
        chmod 0640 ${runtime}/secure-link.conf
        printf 'OFFICE_RABBIT_PASSWORD=%s\n' "$(cat /persist/nextcloud-office-rabbitmq)" > ${runtime}/rabbitmq.env
        ln -sfn ${upstreamConfig}/default.json ${runtime}/default.json
        ln -sfn ${pkgs.stdenv.cc.bintools.dynamicLinker} ${runtime}/ld.so
        jq 'walk(if type == "string" then
          sub("/var/www/nextcloud-office/documentserver/../Data"; "${state}/Data") |
          sub("/var/www/nextcloud-office/documentserver"; "${directory}") |
          sub("/var/lib/nextcloud-office/documentserver"; "${state}") |
          sub("/etc/nextcloud-office/documentserver"; "${upstreamConfig}")
          else . end)' ${upstreamConfig}/production-linux.json > ${runtime}/production-linux.json
        jq -n \
          --rawfile jwt /persist/nextcloud-office-jwt \
          --rawfile secureLink /persist/nextcloud-office-secure-link \
          --rawfile rabbit /persist/nextcloud-office-rabbitmq \
          '{
            storage: {fs: {secretString: ($secureLink | rtrimstr("\n"))}},
            rabbitmq: {url: ("amqp://${serviceUser}:" + ($rabbit | rtrimstr("\n")) + "@127.0.0.1")},
            FileConverter: {converter: {maxprocesscount: 0.5}},
            services: {CoAuthoring: {
              server: {port: ${toString docservicePort}, workerpercpu: 1},
              sql: {dbHost: "/run/postgresql", dbName: "${serviceUser}", dbUser: "${serviceUser}", dbPass: "", connectionlimit: 5},
              redis: {host: "127.0.0.1", port: ${toString redisPort}},
              "request-filtering-agent": {allowPrivateIPAddress: true, allowMetaIPAddress: false},
              secret: (["browser", "inbox", "outbox", "session"] | map({key: ., value: {string: ($jwt | rtrimstr("\n"))}}) | from_entries),
              token: {enable: {browser: true, request: {inbox: true, outbox: true}}}
            }}
          }' > ${runtime}/local.json
        chown ${serviceUser}:${serviceUser} ${runtime}/production-linux.json ${runtime}/local.json
        chmod 0600 ${runtime}/production-linux.json ${runtime}/local.json
        install -d -m 2750 -o ${serviceUser} -g ${config.services.nginx.group} ${state}/App_Data/cache ${state}/App_Data/cache/files
        install -d -m 0700 -o ${serviceUser} -g ${serviceUser} ${state}/Data
        chmod 0755 ${runtime}
      '';
    };
    nextcloud-office-schema = {
      description = "Initialize the Nextcloud Office PostgreSQL schema";
      requires = [ "postgresql.target" ];
      after = [ "postgresql.target" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        User = serviceUser;
      };
      path = [ config.services.postgresql.package ];
      script = ''
        psql --no-psqlrc --no-password --dbname=${serviceUser} --single-transaction \
          --set=ON_ERROR_STOP=1 --file=${directory}/server/schema/postgresql/createdb.sql
      '';
    };
    nextcloud-office-docservice = officeUnit "docservice" "DocService";
    nextcloud-office-converter = officeUnit "converter" "FileConverter";
    nextcloud-office-drain = {
      description = "Drain active Office edits before the guest stops";
      wantedBy = [ "multi-user.target" ];
      # Keep the drain ordered before this stack on shutdown. A restart of
      # Nginx or the converter alone must not put DocService into shutdown mode.
      after = [
        "nextcloud-office-docservice.service"
        "nextcloud-office-converter.service"
        "nginx.service"
        "phpfpm-nextcloud.service"
        "postgresql.service"
        "redis-nextcloud.service"
        "service-tailscale-serve.service"
        "tailscaled.service"
      ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${pkgs.coreutils}/bin/true";
        ExecStop = "${lib.getExe pkgs.curl} --fail --silent --show-error --max-time 90 --request PUT http://127.0.0.1:${toString docservicePort}/internal/cluster/inactive";
        TimeoutStopSec = "95s";
      };
    };
  };
}
