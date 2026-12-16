# Shared by the guest, host firewall and operator instructions. Radio 2 uses
# the TI ZNP protocol; changing this endpoint also requires rebuilding the guest.
{
  bridge = "incusha0";
  ipv4 = "10.78.0.1/24";
  ipv6 = "fd78:1ab0::1/64";
  radioAddress = "192.168.1.2";
  radioPort = 7638;
}
