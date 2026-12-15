# Expose the local Incus API through Tailscale and schedule certificate renewal.
{ config, pkgs, ... }:
{
  # TLS terminates in Incus; Serve only transports the original TCP stream.
  virtualisation.incus.preseed.config."core.https_address" = "127.0.0.1:8443";
  services.serviceTailscale = {
    tcpForwards."443" = "tcp://127.0.0.1:8443";
    upstreamServices = [ "incus-tailscale.service" ];
  };

  systemd.services.incus-tailscale = {
    description = "Install and renew the Tailscale HTTPS certificate in Incus";
    wants = [ "network-online.target" ];
    requires = [
      "service-tailscale-activate.service"
      "incus.service"
      "incus-preseed.service"
    ];
    after = [
      "network-online.target"
      "service-tailscale-activate.service"
      "incus-preseed.service"
    ];
    path = [
      config.services.tailscale.package
      config.virtualisation.incus.clientPackage
      pkgs.jq
      pkgs.coreutils
    ];
    environment.INCUS_CONF = "/run/incus-tailscale/client";
    enableStrictShellChecks = true;
    script = builtins.readFile ./scripts/incus-tailscale.sh;
    serviceConfig = {
      ExecStartPre = "${
        pkgs.callPackage ../../packages/enroll-service/package.nix { }
      }/bin/enroll-service status tailscale";
      Type = "oneshot";
      RuntimeDirectory = "incus-tailscale";
      RuntimeDirectoryMode = "0700";
      UMask = "0077";
      ProtectSystem = "strict";
      ProtectHome = true;
      PrivateTmp = true;
      NoNewPrivileges = true;
      Restart = "on-failure";
      RestartSec = "5min";
      TimeoutStartSec = "2min";
    };
  };
  systemd.timers.incus-tailscale = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "2min";
      OnUnitActiveSec = "12h";
      RandomizedDelaySec = "1min";
    };
  };
}
