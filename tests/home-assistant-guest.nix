{
  lib,
  guest,
  host,
}:
let
  c = guest.config;
  h = host.config;
  radio = import ../guests/home-assistant/network.nix;
  profiles = h.virtualisation.incus.preseed.profiles;
  projects = h.virtualisation.incus.preseed.projects;
  findProfile =
    project: lib.findFirst (p: p.project == project && p.name == "home-assistant") null profiles;
  findProject = project: lib.findFirst (p: p.name == project) null projects;
in
assert c.boot.isContainer;
assert c.services.incusGuestPersistence.identityFromIncus;
assert !c.services.incusGuestPersistence.secondary;
assert c.services.incusGuestPersistence.project == null;
assert c.services.incusGuestPersistence.name == null;
assert builtins.all
  (name: builtins.elem "incus-guest-persistence.service" c.systemd.services.${name}.requires)
  [
    "home-assistant"
    "home-assistant-state"
    "tailscaled"
    "home-assistant-tailscale-resume"
    "home-assistant-serve"
  ];
assert c.services.home-assistant.configDir == "/persist/home-assistant";
assert c.services.home-assistant.config.http.server_host == "127.0.0.1";
assert c.services.home-assistant.config.http.trusted_proxies == [ "127.0.0.1" ];
assert c.services.home-assistant.config ? zha;
assert c.services.home-assistant.config ? mobile_app;
assert !(c.services.home-assistant.config ? default_config);
assert !(c.services.home-assistant.config.homeassistant ? auth_providers);
assert !(c.services.home-assistant.config ? mqtt);
assert !c.services.mosquitto.enable;
assert !c.services.zigbee2mqtt.enable;
assert !c.services.home-assistant.openFirewall;
assert !c.services.home-assistant.openFirewallForComponents;
assert !c.services.home-assistant.configWritable;
assert builtins.elem "--skip-pip" c.services.home-assistant.extraArgs;
assert c.systemd.services.home-assistant.serviceConfig.PrivateDevices;
assert c.systemd.services.home-assistant.serviceConfig.AmbientCapabilities == [ "" ];
assert c.networking.firewall.allowedTCPPorts == [ ];
assert c.networking.firewall.interfaces.tailscale0.allowedTCPPorts == [ 443 ];
assert !c.services.openssh.enable;
assert c.services.serviceEnrollment.credentials.tailscale.stateDir == "/persist/tailscale";
assert lib.hasInfix
  "meta skuid ${toString c.users.users.hass.uid} tcp dport ${toString radio.radioPort} accept"
  c.networking.nftables.tables.home-assistant-radio.content;
assert (findProfile "prod").devices.eth0.network == radio.bridge;
assert (findProfile "test").devices.eth0.network == "incusbr0";
assert (findProject "test").config."restricted.networks.access" == "incusbr0";
assert (findProject "test").config."restricted.devices.nic" == "managed";
assert
  h.lab.network.guestIPv4TCPExceptions == [
    {
      inherit (radio) bridge;
      address = radio.radioAddress;
      port = radio.radioPort;
    }
  ];
true
