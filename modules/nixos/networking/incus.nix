# Configure the managed guest bridge, DHCP, DNS, and outbound NAT.
{
  virtualisation.incus.preseed = {
    networks = [
      {
        name = "incusbr0";
        type = "bridge";
        config = {
          "ipv4.address" = "10.77.0.1/24";
          "ipv4.nat" = "true";
          "ipv6.address" = "fd77:1ab0::1/64";
          "ipv6.nat" = "true";
          "ipv6.dhcp.stateful" = "true";
          "dns.mode" = "none";
          "raw.dnsmasq" =
            "no-resolv\nserver=1.1.1.1\nserver=9.9.9.9\nserver=2606:4700:4700::1111\nserver=2620:fe::fe";
        };
      }
    ];
  };
  networking.firewall.interfaces.incusbr0 = {
    allowedTCPPorts = [ 53 ];
    allowedUDPPorts = [
      53
      67
      547
    ];
  };
  # Forwarding must not disable IPv6 router-advertisement learning upstream.
  boot.kernel.sysctl = {
    "net.ipv4.ip_forward" = 1;
    "net.ipv6.conf.all.forwarding" = 1;
  };
}
