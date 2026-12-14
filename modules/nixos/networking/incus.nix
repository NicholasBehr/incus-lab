# Configure the managed guest bridge, DHCP, DNS, and outbound NAT.
{ config, lib, ... }:
{
  imports = [ ./options.nix ];
  lab.network.guestBridges.incusbr0 = {
    ipv4 = "10.77.0.1/24";
    ipv6 = "fd77:1ab0::1/64";
  };
  virtualisation.incus.preseed = {
    networks = lib.mapAttrsToList (name: bridge: {
      inherit name;
      type = "bridge";
      config = {
        "ipv4.address" = bridge.ipv4;
        "ipv4.nat" = "true";
        "ipv6.address" = bridge.ipv6;
        "ipv6.nat" = "true";
        "ipv6.dhcp.stateful" = "true";
        "dns.mode" = "none";
        "raw.dnsmasq" =
          "no-resolv\nserver=1.1.1.1\nserver=9.9.9.9\nserver=2606:4700:4700::1111\nserver=2620:fe::fe";
      };
    }) config.lab.network.guestBridges;
  };
  networking.firewall.interfaces = lib.mapAttrs (_: _: {
    allowedTCPPorts = [ 53 ];
    allowedUDPPorts = [
      53
      67
      547
    ];
  }) config.lab.network.guestBridges;
  # Forwarding must not disable IPv6 router-advertisement learning upstream.
  boot.kernel.sysctl = {
    "net.ipv4.ip_forward" = 1;
    "net.ipv6.conf.all.forwarding" = 1;
  };
}
