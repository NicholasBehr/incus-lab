# Set host-wide Nix, administrator account, and journal policy.
{ pkgs, ... }:
{
  environment.systemPackages = [ pkgs.git ];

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

  documentation.nixos.enable = false;
  services = {
    resolved.enable = true;
    openssh.enable = false;
    journald.settings.Journal = {
      Storage = "persistent";
      SystemMaxUse = "256M";
      MaxRetentionSec = "14day";
    };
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
