{
  fileSystems."/persist".neededForBoot = true;
  fileSystems."/nix".neededForBoot = true;

  environment.persistence."/persist" = {
    hideMounts = true;
    files = [ "/etc/machine-id" ];
    directories = [
      "/var/lib/nixos"
      "/var/lib/systemd"
    ];
  };
}
