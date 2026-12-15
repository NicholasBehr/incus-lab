{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  radio = import ./network.nix;
in
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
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
    pkgs.curl
    pkgs.jq
  ];
  services.openssh.enable = false;
  networking.firewall.enable = true;
  # The host grants only this service's bridge access to the radio. Inside the
  # guest only hass may open its TCP socket; management HTTP remains blocked.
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
    ];
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:app";
    stateDirectory = "/persist/tailscale";
    tlsTerminatedUpstream = "tcp://127.0.0.1:8123";
    upstreamServices = [ "home-assistant.service" ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";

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
      bindsTo = [ "nftables.service" ];
      after = [
        "home-assistant-state.service"
        "nftables.service"
      ];
      serviceConfig.PrivateDevices = true;
    };

  };
  system.stateVersion = "26.11";
}
