{ guest }:
let
  inherit (guest) lib;
  c = guest.config;
  deployment = import ../guests/nextcloud/deployment.nix;
in
assert c.services.serviceEnrollment.credentials.tailscale.tag == "tag:nextcloud";
assert import ./guest-health.nix {
  inherit guest;
  kind = "nextcloud";
};
assert c.boot.isContainer;
assert !deployment.nesting;
assert deployment.cpu == "2";
assert deployment.memory == "4GiB";
assert deployment.volumes.persist.pool == "fast";
assert
  deployment.volumes.data == {
    backup = true;
    pool = "fast";
    size = "1TB";
  };
assert c.services.incusGuestPersistence.identityFromIncus;
assert c.services.incusGuestPersistence.secondary;
assert lib.hasSuffix "/bin/guest-state status" (
  builtins.head c.systemd.services.nextcloud-setup.serviceConfig.ExecStartPre
);
assert lib.hasInfix "/bin/psql " (
  lib.last c.systemd.services.nextcloud-setup.serviceConfig.ExecStartPre
);
assert c.services.nextcloud.settings.datadirectory == "/data/nextcloud";
assert builtins.all
  (name: builtins.elem "incus-guest-persistence.service" c.systemd.services.${name}.requires)
  [
    "nextcloud-setup"
    "phpfpm-nextcloud"
    "postgresql"
    "redis-nextcloud"
    "redis-nextcloud-office"
    "rabbitmq"
    "nextcloud-office-state"
    "nextcloud-office-converter"
    "nextcloud-office-docservice"
  ];
assert c.services.serviceTailscale.stateDirectory == "/persist/tailscale";
assert c.services.serviceTailscale.serve."/" == "http://127.0.0.1:8080";
assert
  c.services.nginx.virtualHosts.localhost.locations."^~ /office/".proxyPass
  == "http://127.0.0.1:8081/";
assert builtins.elem "nginx.service" c.systemd.services.nextcloud-office-drain.after;
assert builtins.elem "redis-nextcloud.service" c.systemd.services.nextcloud-office-drain.after;
assert !builtins.elem "nginx.service" c.systemd.services.nextcloud-office-drain.requires;
assert c.networking.firewall.allowedTCPPorts == [ ];
assert c.networking.firewall.interfaces.tailscale0.allowedTCPPorts == [ 443 ];
assert builtins.all (vhost: builtins.all (listener: listener.addr == "127.0.0.1") vhost.listen) (
  builtins.attrValues c.services.nginx.virtualHosts
);
assert c.services.nextcloud.extraApps ? eurooffice;
assert c.services.nextcloud.nginx.enableFastcgiRequestBuffering;
assert c.services.nextcloud.settings.maintenance_window_start == 2;
assert c.services.nextcloud.phpOptions."opcache.interned_strings_buffer" == "32";
assert c.services.nextcloud.settings.trusted_proxies == [ "127.0.0.1" ];
true
