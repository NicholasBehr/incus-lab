{ name, instanceType }:
{ pkgs, ... }:
{
  imports = [
    ../modules/nixos/guest-persistence.nix
    ../modules/nixos/service-tailscale.nix
  ];

  services.incusGuestPersistence = {
    enable = true;
    project = "test";
    inherit name instanceType;
    guardedServices = [ "reference-http" ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = "test";
    service = name;
    inherit instanceType;
  };

  services.serviceTailscale = {
    enable = true;
    tag = "tag:reference";
    stateDirectory = "/persist/tailscale";
    serve."/" = "http://127.0.0.1:8080";
    upstreamServices = [ "reference-http.service" ];
  };

  # A tiny read-only workload. Provision /persist/state/index.html on the
  # volume before starting it; expose it only through an authenticated
  # tailnet service after enrolling a disposable test identity.
  systemd.services.reference-http = {
    description = "Reference service over loopback";
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      ExecStart = "${pkgs.python3}/bin/python3 -m http.server 8080 --bind 127.0.0.1 --directory /persist/state";
      DynamicUser = true;
      NoNewPrivileges = true;
      PrivateTmp = true;
      ProtectSystem = "strict";
      ProtectHome = true;
    };
  };

  networking.firewall.enable = true;
  system.stateVersion = "26.11";
}
