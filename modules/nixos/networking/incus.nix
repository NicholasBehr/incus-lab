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
        # Preseed merges existing keys. Clear the old override explicitly so
        # Incus confines dnsmasq and advertises public resolvers directly.
        "raw.dnsmasq" = "";
        "dns.nameservers" = lib.concatStringsSep "," (import ./public-dns.nix);
      };
    }) config.lab.network.guestBridges;
  };
  networking.firewall.interfaces = lib.mapAttrs (_: _: {
    allowedUDPPorts = [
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
