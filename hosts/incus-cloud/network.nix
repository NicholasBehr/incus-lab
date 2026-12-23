{ lib, ... }:
{
  # Apply private and metadata address restrictions to UDP transport too.
  lab.network.allowGuestLanTransport = false;
  lab.network.guestBridges.incusbr0 = {
    ipv4 = lib.mkForce "10.79.0.1/24";
    ipv6 = lib.mkForce "fd77:1ab2::1/64";
  };
  # The installer records the provider-assigned IPv6 address outside the Nix store.
  systemd.network.networks."10-uplink".networkConfig.DHCP = lib.mkForce "ipv4";
  environment.etc."systemd/network/10-uplink.network.d/50-provider.conf".source =
    "/persist/network/provider.conf";
}
