{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  radio = import ./network.nix;
  zigbee = config.services.zigbee2mqtt;
  guestState = pkgs.callPackage ../../packages/guest-state/package.nix { };
  # Zigbee2MQTT writes generated network credentials back to its configuration.
  seed = (pkgs.formats.yaml { }).generate "zigbee2mqtt.yaml" (
    removeAttrs zigbee.settings [ "permit_join" ]
  );
  initializer = pkgs.rustPlatform.buildRustPackage {
    pname = "initialize-zigbee2mqtt";
    version = "0.1.0";
    src = ./zigbee;
    cargoLock.lockFile = ./zigbee/Cargo.lock;
  };
  initializeZigbee = "${initializer}/bin/initialize-zigbee2mqtt";
  enrollZigbee = pkgs.writeShellScriptBin "enroll-zigbee2mqtt-admin" ''
    set -eu
    umask 077
    ${guestState}/bin/guest-state status
    cd ${zigbee.dataDir}
    ${lib.getExe' pkgs.util-linux "runuser"} -u zigbee2mqtt -- ${initializeZigbee} --enroll
    ${pkgs.systemd}/bin/systemctl restart zigbee2mqtt.service
  '';
  productionRadio = pkgs.writeShellScript "production-radio" ''
    set -eo pipefail
    ${guestState}/bin/guest-state identity | ${pkgs.jq}/bin/jq -e '.project == "prod"' >/dev/null
  '';
in
{
  imports = [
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
      name = "home-assistant-container-image";
    }
  );
  networking.hostName = "";
  time.timeZone = "Europe/Berlin";
  environment.systemPackages = [
    enrollZigbee
    pkgs.curl
    pkgs.jq
  ];
  services.openssh.enable = false;
  networking.firewall.enable = true;
  # The host grants only this service's bridge access to the radio. Inside the
  # guest only Zigbee2MQTT may open its TCP socket. Management HTTP stays blocked.
  networking.nftables = {
    enable = true;
    tables.home-assistant-ingress = {
      family = "inet";
      content = ''
        chain input {
          type filter hook input priority filter - 20; policy accept;
          tcp dport 8123 iifname "lo" ip daddr 127.0.0.1 accept
          tcp dport 8123 iifname "lo" ip6 daddr ::1 accept
          tcp dport 8123 reject with tcp reset
        }
      '';
    };
    tables.home-assistant-radio = {
      family = "inet";
      content = ''
        chain output {
          type filter hook output priority filter - 20; policy accept;
          oifname { "lo", "tailscale0" } accept
          ip daddr ${radio.radioAddress} meta skuid ${toString config.users.users.zigbee2mqtt.uid} tcp dport ${toString radio.radioPort} accept
          ip daddr ${radio.radioAddress} counter drop
        }
      '';
    };
  };
  services.guestHealth = {
    units = [
      "home-assistant"
      "mosquitto"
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
        "http://127.0.0.1:8081/"
      ];
    };
  };
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    guardedServices = [
      "home-assistant-state"
      "home-assistant"
      "mosquitto"
      "zigbee2mqtt"
      "nginx"
    ];
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:home-assistant";
    stateDirectory = "/persist/tailscale";
    tlsTerminatedUpstream = "tcp://127.0.0.1:8081";
    upstreamServices = [ "nginx.service" ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";

  };

  services.nginx = {
    enable = true;
    virtualHosts.localhost = {
      listen = [
        {
          addr = "127.0.0.1";
          port = 8081;
        }
      ];
      extraConfig = ''
        absolute_redirect off;
        access_log off;
        proxy_read_timeout 1h;
        proxy_buffering off;
      '';
      locations."/" = {
        proxyPass = "http://127.0.0.1:8123";
        proxyWebsockets = true;
        extraConfig = ''
          proxy_set_header Host $host;
          client_max_body_size 0;
          proxy_request_buffering off;
        '';
      };
      locations."= /zigbee2mqtt".return = "308 /zigbee2mqtt/";
      locations."/zigbee2mqtt/" = {
        # Preserve the prefix, including /zigbee2mqtt/api for WebSockets.
        proxyPass = "http://127.0.0.1:8080";
        proxyWebsockets = true;
        # Upstream errors can include the WebSocket token in the request URI.
        extraConfig = ''
          error_log /dev/null;
          proxy_set_header Host $host;
        '';
      };
    };
  };

  # Create these directories only after validating /persist.
  users.users.mosquitto.createHome = lib.mkForce false;
  users.users.zigbee2mqtt.createHome = lib.mkForce false;
  services.mosquitto = {
    enable = true;
    dataDir = "/persist/mosquitto";
    listeners = [
      {
        address = "127.0.0.1";
        port = 1883;
        omitPasswordAuth = true;
        settings.allow_anonymous = true;
        acl = [
          "topic readwrite homeassistant/#"
          "topic readwrite zigbee2mqtt/#"
        ];
      }
    ];
  };
  services.zigbee2mqtt = {
    enable = true;
    dataDir = "/persist/zigbee2mqtt";
    settings = {
      version = 5;
      mqtt.server = "mqtt://127.0.0.1:1883";
      serial = {
        adapter = "zstack";
        port = "tcp://${radio.radioAddress}:${toString radio.radioPort}";
      };
      homeassistant.enabled = true;
      frontend = {
        enabled = true;
        host = "127.0.0.1";
        port = 8080;
        base_url = "/zigbee2mqtt";
        auth_token = "!frontend-secret.yaml auth_token";
      };
      advanced = {
        network_key = "GENERATE";
        pan_id = "GENERATE";
        ext_pan_id = "GENERATE";
      };
    };
  };

  services.home-assistant = {
    enable = true;
    package =
      (pkgs.home-assistant.override {
        packageOverrides = _final: prev: {
          # https://github.com/home-assistant/core/issues/184270
          pyatv = prev.pyatv.overridePythonAttrs (old: {
            patches = (old.patches or [ ]) ++ [ ./pyatv-unicast-services.patch ];
          });
        };
      }).overrideAttrs
        (old: {
          doInstallCheck = false;
          patches = (old.patches or [ ]) ++ [
            ./declarative-onboarding.patch
            ./explicit-airplay.patch
          ];
        });
    configDir = "/persist/home-assistant";
    # Avoid default_config's Bluetooth, multicast discovery and cloud services.
    # Include dependencies in the immutable image; never install them at runtime.
    extraComponents = [
      "apple_tv"
      "mqtt"
      "mobile_app"
    ];
    extraArgs = [ "--skip-pip" ];
    config = {
      homeassistant = {
        name = "Home";
        time_zone = config.time.timeZone;
        unit_system = "metric";
      };
      frontend = { };
      lovelace.dashboards.zigbee-admin = {
        mode = "yaml";
        title = "Zigbee2MQTT";
        icon = "mdi:zigbee";
        require_admin = true;
        show_in_sidebar = true;
        filename = toString (
          pkgs.writeText "zigbee-admin.yaml" ''
            views:
              - title: Zigbee2MQTT
                cards:
                  - type: button
                    name: Open Zigbee2MQTT
                    icon: mdi:zigbee
                    tap_action:
                      action: url
                      url_path: /zigbee2mqtt/
          ''
        );
      };
      config = { };
      history = { };
      logbook = { };
      recorder = {
        db_url = "sqlite:////persist/home-assistant/home-assistant_v2.db";
        purge_keep_days = 30;
      };
      mobile_app = { };
      automation = "!include automations.yaml";
      script = { };
      scene = [ ];
    };
  };
  systemd.services = {
    home-assistant-state = {
      description = "Prepare guarded Home Assistant state";
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        UMask = "0077";
      };
      script = ''
        ${pkgs.coreutils}/bin/install -d -m 0700 -o hass -g hass /persist/home-assistant
        ${pkgs.coreutils}/bin/install -d -m 0700 -o mosquitto -g mosquitto ${config.services.mosquitto.dataDir}
        ${pkgs.coreutils}/bin/install -d -m 0700 -o zigbee2mqtt -g zigbee2mqtt ${zigbee.dataDir}
      '';
    };
    mosquitto = {
      requires = [ "home-assistant-state.service" ];
      after = [ "home-assistant-state.service" ];
    };
    zigbee2mqtt = {
      requires = [ "mosquitto.service" ];
      bindsTo = [ "nftables.service" ];
      after = [
        "mosquitto.service"
        "nftables.service"
      ];
      environment.ZIGBEE2MQTT_CONFIG_SERIAL_PORT = zigbee.settings.serial.port;
      serviceConfig = {
        ExecCondition = "+${productionRadio}";
        # Replace Nixpkgs' unconditional config copy, retaining the per-start guard.
        ExecStartPre = lib.mkForce [
          "+${guestState}/bin/guest-state status"
          "${initializeZigbee} ${seed}"
        ];
      };
    };
    home-assistant = {
      path = [ pkgs.iproute2 ];
      preStart = lib.mkBefore ''
        if [ ! -e /persist/home-assistant/automations.yaml ]; then
          echo '[]' > /persist/home-assistant/automations.yaml
        fi
      '';
      wants = [
        "mosquitto.service"
        "network-online.target"
      ];
      requires = [ "home-assistant-state.service" ];
      bindsTo = [ "nftables.service" ];
      # Zeroconf selects source addresses at startup. Order after the boot
      # activation attempt but allow local setup before Tailscale enrollment.
      after = [
        "home-assistant-state.service"
        "mosquitto.service"
        "nftables.service"
        "network-online.target"
        "service-tailscale-activate.service"
      ];
      serviceConfig.PrivateDevices = true;
    };

  };
  system.stateVersion = "26.11";
}
