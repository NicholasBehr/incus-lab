# Host settings use the same provider lifecycle as the guests.
{
  imports = [ ./service-tailscale.nix ];
  services.serviceTailscale = {
    enable = true;
    tag = "tag:incus-host";
    ssh = true;
    netfilterMode = "off";
  };
  services.tailscale.port = 41641;
  networking.firewall.checkReversePath = "loose";
  networking.firewall.interfaces.tailscale0.allowedTCPPorts = [ 22 ];
  environment.persistence."/persist".directories = [
    {
      directory = "/var/lib/tailscale";
      mode = "0700";
    }
  ];
}
