{
  # Include all routed local ranges, including globally addressed LAN subnets.
  # These are application restrictions; Tailscale transport is exempt.
  lab.network.localIPv4 = [ "192.168.0.0/16" ];
  lab.network.localIPv6 = [ ];
}
