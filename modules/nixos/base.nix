{
  nix.settings = {
    experimental-features = [
      "nix-command"
      "flakes"
    ];
    allowed-users = [
      "root"
      "@wheel"
    ];
    trusted-users = [ "root" ];
  };

  time.timeZone = "Etc/UTC";
  documentation.nixos.enable = false;
  networking = {
    useDHCP = false;
    useNetworkd = true;
    nftables.enable = true;
    firewall = {
      enable = true;
      # Guest forwarding needs explicit rules when networks are provisioned.
      filterForward = true;
    };
  };
  systemd.network = {
    enable = true;
    networks."10-uplink" = {
      matchConfig.Type = "ether";
      matchConfig.Kind = "!bridge !veth !tun !tap !dummy";
      networkConfig.DHCP = "yes";
      linkConfig.RequiredForOnline = "routable";
      dhcpV4Config.UseDNS = true;
    };
  };
  services = {
    resolved.enable = true;
    openssh.enable = false;
    journald.extraConfig = ''
      Storage=persistent
      SystemMaxUse=256M
      MaxRetentionSec=14day
    '';
  };
  security.sudo.wheelNeedsPassword = true;
  users = {
    mutableUsers = false;
    users = {
      root.hashedPassword = "!";
      admin = {
        isNormalUser = true;
        extraGroups = [ "wheel" ];
        # Created on the mounted target during installation, never in Git/Nix.
        hashedPasswordFile = "/persist/secrets/admin-password";
      };
    };
  };

  # State belongs beside the account and logging policy that require it.
  environment.persistence."/persist".directories = [
    "/var/log/journal"
    {
      directory = "/home/admin";
      user = "admin";
      group = "users";
      mode = "0700";
    }
  ];
}
