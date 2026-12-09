# Enable Tailscale SSH and preserve the host’s tailnet identity.
{
  services.tailscale = {
    enable = true;
    port = 41641;
    openFirewall = true;
    useRoutingFeatures = "none";
    disableTaildrop = true;
    # The host owns its firewall. No routes or relay are advertised.
    extraSetFlags = [
      "--ssh"
      "--accept-routes=false"
      "--netfilter-mode=off"
    ];
  };

  networking.firewall.checkReversePath = "loose";
  networking.firewall.interfaces.tailscale0.allowedTCPPorts = [
    22
  ];
  environment.persistence."/persist".directories = [
    {
      directory = "/var/lib/tailscale";
      mode = "0700";
    }
  ];
}
