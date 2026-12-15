{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  enrollment = pkgs.callPackage ../../packages/service-enroll/package.nix { };
  radio = import ./network.nix;
in
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/service-enrollment.nix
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
    pkgs.curl
    pkgs.jq
  ];
  services.openssh.enable = false;
  networking.firewall = {
    enable = true;
    interfaces.tailscale0.allowedTCPPorts = [ 443 ];
  };
  # The host grants only this service's bridge access to the radio. Inside the
  # guest only hass may open its TCP socket; management HTTP remains blocked.
  networking.nftables = {
    enable = true;
    tables.home-assistant-radio = {
      family = "inet";
      content = ''
        chain output {
          type filter hook output priority filter - 20; policy accept;
          oifname { "lo", "tailscale0" } accept
          ip daddr ${radio.radioAddress} meta skuid ${toString config.users.users.hass.uid} tcp dport ${toString radio.radioPort} accept
          ip daddr ${radio.radioAddress} counter drop
        }
      '';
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
      "tailscaled"
      "home-assistant-tailscale-resume"
      "home-assistant-serve"
    ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
    credentials.tailscale = {
      kind = "tailscale";
      binary = "${pkgs.tailscale}/bin/tailscale";
      stateDir = "/persist/tailscale";
      uid = 0;
      gid = 0;
      home = "/root";
      tag = "tag:app";
    };
  };
  services.tailscale = {
    enable = true;
    openFirewall = true;
    useRoutingFeatures = "none";
    disableTaildrop = true;
    extraDaemonFlags = [ "--state=/persist/tailscale/tailscaled.state" ];
    extraSetFlags = [
      "--ssh=false"
      "--accept-routes=false"
    ];
  };
  services.home-assistant = {
    enable = true;
    package = pkgs.home-assistant.overrideAttrs (old: {
      doInstallCheck = false;
      patches = (old.patches or [ ]) ++ [ ./declarative-onboarding.patch ];
    });
    configDir = "/persist/home-assistant";
    # Avoid default_config's Bluetooth, multicast discovery and cloud services.
    # Include dependencies in the immutable image; never install them at runtime.
    extraComponents = [
      "zha"
      "mobile_app"
    ];
    extraArgs = [ "--skip-pip" ];
    config = {
      homeassistant = {
        name = "Home";
        time_zone = config.time.timeZone;
        unit_system = "metric";
      };
      http = {
        server_host = "127.0.0.1";
        server_port = 8123;
        use_x_forwarded_for = true;
        trusted_proxies = [ "127.0.0.1" ];
      };
      frontend = { };
      config = { };
      history = { };
      logbook = { };
      recorder = {
        db_url = "sqlite:////persist/home-assistant/home-assistant_v2.db";
        purge_keep_days = 30;
      };
      mobile_app = { };
      zha = { };
      automation = [ ];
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
      '';
    };
    home-assistant = {
      requires = [ "home-assistant-state.service" ];
      after = [ "home-assistant-state.service" ];
      serviceConfig.PrivateDevices = true;
    };
    tailscaled.preStart = "${pkgs.coreutils}/bin/install -d -m 0700 /persist/tailscale";
    home-assistant-tailscale-resume = {
      wantedBy = [ "multi-user.target" ];
      requires = [ "tailscaled.service" ];
      after = [ "tailscaled.service" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStartPre = "${pkgs.coreutils}/bin/test -s /persist/tailscale/tailscaled.state";
        ExecStart = "${enrollment}/bin/service-enroll resume tailscale";
        Restart = "on-failure";
        RestartSec = "30s";
      };
    };
    home-assistant-serve = {
      wantedBy = [ "multi-user.target" ];
      requires = [
        "tailscaled.service"
        "home-assistant-tailscale-resume.service"
      ];
      wants = [ "home-assistant.service" ];
      after = [
        "tailscaled.service"
        "home-assistant-tailscale-resume.service"
      ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${pkgs.tailscale}/bin/tailscale serve --bg --https=443 http://127.0.0.1:8123";
        Restart = "on-failure";
        RestartSec = "30s";
      };
    };
  };
  system.stateVersion = "26.11";
}
