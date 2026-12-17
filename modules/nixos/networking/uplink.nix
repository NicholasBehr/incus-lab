# Bring up the physical uplink with networkd and enable the host firewall.
{
  networking = {
    useDHCP = false;
    useNetworkd = true;
    nftables.enable = true;
    firewall = {
      enable = true;
      filterForward = true;
    };
  };
  systemd.network = {
    enable = true;
    # Several physical ports may be unplugged; one routable uplink is enough.
    wait-online.anyInterface = true;
    networks."10-uplink" = {
      matchConfig.Type = "ether";
      # One leading ! negates the whole list. Incus owns both ends of each veth.
      matchConfig.Kind = "!bridge veth tun tap dummy";
      networkConfig.DHCP = "yes";
      linkConfig.RequiredForOnline = "routable";
      # Either family is sufficient; a missing IPv6 uplink must not delay boot.
      linkConfig.RequiredFamilyForOnline = "any";
      networkConfig.IPv6AcceptRA = true;
      dhcpV4Config.UseDNS = false;
      dhcpV6Config.UseDNS = false;
      ipv6AcceptRAConfig.UseDNS = false;
    };
  };
  # Avoid granting arbitrary LAN DNS access to host applications.
  networking.nameservers = [
    "1.1.1.1"
    "9.9.9.9"
    "2606:4700:4700::1111"
    "2620:fe::fe"
  ];
  services.resolved.settings.Resolve = {
    LLMNR = false;
    MulticastDNS = false;
  };
}
