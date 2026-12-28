{ guest }:
let
  c = guest.config;
  app = c.services.immich;
  deployment = import ../guests/immich/deployment.nix;
  guards = [
    "immich-state"
    "immich-server"
    "immich-machine-learning"
    "postgresql"
    "postgresql-setup"
    "redis-immich"
    "tailscaled"
  ];
in
assert c.services.serviceEnrollment.credentials.tailscale.tag == "tag:immich";
assert import ./guest-health.nix {
  inherit guest;
  kind = "immich";
};
assert c.boot.isContainer && !deployment.nesting;
assert deployment.intel_render && c.users.groups.render.gid == 303;
assert deployment.volumes.persist.pool == "fast";
assert
  deployment.volumes.persist-data == {
    pool = "fast";
    size = "1TB";
  };
assert c.services.incusGuestPersistence.identityFromIncus;
assert c.services.incusGuestPersistence.secondary;
assert import ./service-data.nix { inherit guest; };
assert builtins.all (
  name: builtins.elem "incus-guest-persistence.service" c.systemd.services.${name}.requires
) guards;
assert app.package.version == "4.0.0";
assert app.package.machine-learning.version == app.package.version;
assert app.mediaLocation == "/data/immich";
assert app.settings.job.thumbnailGeneration.concurrency == 1;
assert app.settings.ffmpeg.accel == "qsv" && app.settings.ffmpeg.accelDecode;
assert app.settings.ffmpeg.preferredHwDevice == "/dev/dri/renderD128";
assert c.systemd.services.immich-server.serviceConfig.PrivateDevices;
assert builtins.elem "render" c.systemd.services.immich-server.serviceConfig.SupplementaryGroups;
assert c.systemd.services.immich-server.serviceConfig.BindPaths == [ "-/dev/dri/renderD128" ];
assert c.systemd.services.immich-server.serviceConfig.DeviceAllow == [ "/dev/dri/renderD128 rw" ];
assert c.systemd.services.immich-machine-learning.serviceConfig.PrivateDevices;
assert c.systemd.services.immich-machine-learning.serviceConfig.DeviceAllow == [ ];
assert builtins.elem "network-online.target" c.systemd.services.immich-machine-learning.after;
assert builtins.elem "immich-machine-learning.service" c.systemd.services.immich-server.after;
assert !builtins.elem "immich-machine-learning.service" c.systemd.services.immich-server.requires;
assert app.machine-learning.enable && app.accelerationDevices == [ ];
assert app.machine-learning.environment.IMMICH_CPU_ONLY == "1";
assert app.host == "127.0.0.1" && app.machine-learning.environment.IMMICH_HOST == "127.0.0.1";
assert c.services.postgresql.dataDir == "/persist/postgresql/19";
assert c.services.postgresql.settings.listen_addresses == "";
assert c.services.redis.servers.immich.port == 0;
assert c.services.redis.servers.immich.settings.dir == "/persist/redis";
assert c.services.redis.servers.immich.settings.appendonly;
assert c.services.serviceTailscale.serve."/" == "http://127.0.0.1:2283";
assert c.networking.firewall.allowedTCPPorts == [ ];
assert c.networking.firewall.interfaces.tailscale0.allowedTCPPorts == [ 443 ];
assert !c.services.openssh.enable;
true
