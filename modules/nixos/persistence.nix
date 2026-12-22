# Mount persistent filesystems early and retain host identity across root rollbacks.
{
  fileSystems."/persist".neededForBoot = true;
  fileSystems."/nix".neededForBoot = true;

  environment.persistence."/persist" = {
    hideMounts = true;
    files = [ "/etc/machine-id" ];
    directories = [
      "/var/lib/nixos"
      "/var/lib/systemd"
      {
        directory = "/var/cache/incus-backup";
        mode = "0700";
      }
      {
        directory = "/var/lib/incus-backup";
        mode = "0700";
      }
      {
        directory = "/var/lib/incus-backup-credentials";
        mode = "0700";
      }
    ];
  };
}
