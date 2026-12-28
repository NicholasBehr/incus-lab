{ lib, guest }:
let
  c = guest.config;
  deployment = import ../guests/paperless/deployment.nix;
  serve = c.systemd.services.service-tailscale-serve;
  guard = "incus-guest-persistence.service";
  services = [
    "paperless-state"
    "paperless-secret-key"
    "paperless-web"
    "paperless-consumer"
    "paperless-task-queue"
    "paperless-scheduler"
    "postgresql"
    "redis-paperless"
    "tailscaled"
  ];
in
assert c.services.serviceEnrollment.credentials.tailscale.tag == "tag:paperless";
assert import ./guest-health.nix {
  inherit guest;
  kind = "paperless";
};
assert c.boot.isContainer;
assert builtins.elem guest.pkgs.jq c.environment.systemPackages;
assert c.services.incusGuestPersistence.identityFromIncus;
assert c.services.incusGuestPersistence.secondary;
assert deployment.volumes.data.backup;
assert c.services.incusGuestPersistence.project == null;
assert builtins.all (name: builtins.elem guard c.systemd.services.${name}.requires) services;
assert builtins.elem "paperless-state.service" c.systemd.services.paperless-secret-key.requires;
assert builtins.elem "paperless-state.service" c.systemd.services.paperless-secret-key.after;
assert !(builtins.elem "paperless-web.service" serve.requires);
assert builtins.elem "paperless-web.service" serve.after;
assert builtins.elem "paperless-web.service" serve.wants;
assert lib.hasInfix "systemctl restart paperless-web.service" serve.preStart;
assert lib.hasPrefix "3." c.services.paperless.package.version;
assert lib.hasInfix "document_index reindex --if-needed --no-progress-bar"
  c.systemd.services.paperless-scheduler.preStart;
assert c.services.paperless.address == "127.0.0.1";
assert c.services.gotenberg.bindIP == "127.0.0.1";
assert c.services.tika.listenAddress == "127.0.0.1";
assert c.services.gotenberg.chromium.disableRoutes;
assert c.services.gotenberg.downloadFrom.disable;
assert c.services.postgresql.enableTCPIP == false;
assert c.services.postgresql.settings.listen_addresses == "";
assert lib.hasPrefix "/persist/" c.services.postgresql.dataDir;
assert c.services.paperless.mediaDir == "/data/media";
assert c.services.paperless.consumptionDir == "/data/consume";
assert !c.services.paperless.consumptionDirIsPublic;
assert c.services.paperless.settings.PAPERLESS_AI_ENABLED == false;
assert c.services.paperless.settings.PAPERLESS_EMAIL_TASK_CRON == "disable";
assert c.networking.firewall.allowedTCPPorts == [ ];
assert c.networking.firewall.interfaces.tailscale0.allowedTCPPorts == [ 443 ];
assert !c.services.openssh.enable;
true
