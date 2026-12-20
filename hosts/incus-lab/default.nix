{ pkgs, ... }:
{
  imports = [
    ./core.nix
    ./hardware-configuration.nix
    (import ../../modules/nixos/storage/zfs-layout.nix (import ./disk-inventory.nix))
    ./hdd-spindown.nix
    ./boot.nix
  ];

  networking.hostName = "incus-lab";
  # Stable identity for ZFS imports; change this if cloning the host.
  networking.hostId = "1c051ab0";

  services.serviceDeployment.sync = true;
  services.incusBackup = {
    enable = true;
    maintenance.enable = true;
    package = pkgs.callPackage ../../packages/backup-guests/package.nix { };
    repositoryFile = "/var/lib/incus-backup-credentials/repository";
    passphraseFile = "/var/lib/incus-backup-credentials/passphrase";
    sshKeyFile = "/var/lib/incus-backup-credentials/append-only-key";
    knownHostsFile = "/var/lib/incus-backup-credentials/known-hosts";
  };
}
