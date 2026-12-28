{
  lib,
  guest,
  host,
}:
let
  c = guest.config;
  proxy = c.services.nginx.virtualHosts.localhost;
  frontend = c.services.zigbee2mqtt.settings.frontend;
  h = host.config;
  radio = import ../guests/home-assistant/network.nix;
  profiles = h.virtualisation.incus.preseed.profiles;
  projects = h.virtualisation.incus.preseed.projects;
  findProfile =
    project: lib.findFirst (p: p.project == project && p.name == "home-assistant") null profiles;
  findProject = project: lib.findFirst (p: p.name == project) null projects;
in
assert c.services.serviceEnrollment.credentials.tailscale.tag == "tag:home-assistant";
assert import ./guest-health.nix {
  inherit guest;
  kind = "home-assistant";
};
assert c.boot.isContainer;
assert h.services.serviceTailscale.tcpForwards."443" == "tcp://127.0.0.1:8443";
assert builtins.elem "incus-tailscale.service" h.systemd.services.service-tailscale-serve.requires;
assert builtins.elem "service-tailscale-activate.service"
  h.systemd.services.incus-tailscale.requires;
assert builtins.any (
  command: lib.hasInfix "enroll-service status tailscale" command
) h.systemd.services.service-tailscale-serve.serviceConfig.ExecStartPre;
assert
  !(builtins.any (
    command: lib.hasInfix "guest-state" command
  ) h.systemd.services.service-tailscale-serve.serviceConfig.ExecStartPre);
assert !lib.hasInfix "tailscale serve" h.systemd.services.incus-tailscale.script;
assert !builtins.any (package: (package.pname or "") == "guest-state") h.environment.systemPackages;
assert c.services.incusGuestPersistence.identityFromIncus;
assert !c.services.incusGuestPersistence.secondary;
assert c.services.incusGuestPersistence.project == null;
assert c.services.incusGuestPersistence.name == null;
assert builtins.all
  (name: builtins.elem "incus-guest-persistence.service" c.systemd.services.${name}.requires)
  [
    "home-assistant"
    "home-assistant-state"
    "mosquitto"
    "nginx"
    "zigbee2mqtt"
    "tailscaled"
    "service-tailscale-activate"
    "service-tailscale-serve"
  ];
assert c.services.home-assistant.configDir == "/persist/home-assistant";
assert !(c.services.home-assistant.config ? http);
assert c.services.serviceTailscale.tlsTerminatedUpstream == "tcp://127.0.0.1:8081";
assert c.services.serviceTailscale.upstreamServices == [ "nginx.service" ];
assert lib.hasInfix "--tls-terminated-tcp=443 tcp://127.0.0.1:8081"
  c.systemd.services.service-tailscale-serve.script;
assert c.services.nginx.enable;
assert builtins.length proxy.listen == 1;
assert (builtins.head proxy.listen).addr == "127.0.0.1";
assert (builtins.head proxy.listen).port == 8081;
assert proxy.locations."/".proxyPass == "http://127.0.0.1:8123";
assert proxy.locations."/".proxyWebsockets;
assert proxy.locations."/zigbee2mqtt/".proxyPass == "http://127.0.0.1:8080";
assert proxy.locations."/zigbee2mqtt/".proxyWebsockets;
assert builtins.elem "nftables.service" c.systemd.services.home-assistant.bindsTo;
assert builtins.elem "network-online.target" c.systemd.services.home-assistant.wants;
assert builtins.elem "network-online.target" c.systemd.services.home-assistant.after;
assert builtins.elem "service-tailscale-activate.service" c.systemd.services.home-assistant.after;
assert
  !(builtins.elem "service-tailscale-activate.service" c.systemd.services.home-assistant.requires);
assert !(c.services.home-assistant.config ? zha);
assert !(builtins.elem "zha" c.services.home-assistant.extraComponents);
assert builtins.elem "apple_tv" c.services.home-assistant.extraComponents;
assert builtins.elem "mqtt" c.services.home-assistant.extraComponents;
assert c.services.home-assistant.config ? mobile_app;
assert c.services.home-assistant.config.automation == "!include automations.yaml";
assert c.services.home-assistant.config.lovelace.dashboards.zigbee-admin.require_admin;
assert c.services.home-assistant.config.lovelace.dashboards.zigbee-admin.show_in_sidebar;
assert !(c.services.home-assistant.config ? default_config);
assert !(c.services.home-assistant.config.homeassistant ? auth_providers);
assert !(c.services.home-assistant.config ? mqtt);
assert c.services.mosquitto.enable;
assert c.services.mosquitto.dataDir == "/persist/mosquitto";
assert c.services.mosquitto.persistence;
assert builtins.length c.services.mosquitto.listeners == 1;
assert (builtins.head c.services.mosquitto.listeners).address == "127.0.0.1";
assert (builtins.head c.services.mosquitto.listeners).port == 1883;
assert c.services.zigbee2mqtt.enable;
assert c.services.zigbee2mqtt.dataDir == "/persist/zigbee2mqtt";
assert c.services.zigbee2mqtt.settings.homeassistant.enabled;
assert frontend.enabled;
assert frontend.host == "127.0.0.1";
assert frontend.port == 8080;
assert frontend.base_url == "/zigbee2mqtt";
assert frontend.auth_token == "!frontend-secret.yaml auth_token";
assert c.services.zigbee2mqtt.settings.mqtt.server == "mqtt://127.0.0.1:1883";
assert c.services.zigbee2mqtt.settings.serial.adapter == "zstack";
assert
  c.services.zigbee2mqtt.settings.serial.port
  == "tcp://${radio.radioAddress}:${toString radio.radioPort}";
assert c.services.zigbee2mqtt.settings.advanced.network_key == "GENERATE";
assert builtins.elem "nftables.service" c.systemd.services.zigbee2mqtt.bindsTo;
assert builtins.elem "mosquitto.service" c.systemd.services.zigbee2mqtt.requires;
assert lib.hasInfix "guest-state status" (
  builtins.head c.systemd.services.zigbee2mqtt.serviceConfig.ExecStartPre
);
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
  "meta skuid ${toString c.users.users.zigbee2mqtt.uid} tcp dport ${toString radio.radioPort} accept"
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
