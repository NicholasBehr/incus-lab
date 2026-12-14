let
  homeAssistant = import ../../guests/home-assistant/network.nix;
in
{
  # Include all routed local ranges, including globally addressed LAN subnets.
  # These are application restrictions; Tailscale transport is exempt.
  lab.network.localIPv4 = [ "192.168.0.0/16" ];
  lab.network.localIPv6 = [ ];
  lab.network.guestBridges.${homeAssistant.bridge} = {
    inherit (homeAssistant) ipv4 ipv6;
  };
  lab.network.guestIPv4TCPExceptions = [
    {
      inherit (homeAssistant) bridge;
      address = homeAssistant.radioAddress;
      port = homeAssistant.radioPort;
    }
  ];
}
