{ pkgs, ... }:
{
  imports = [
    ./hardware-configuration.nix
    (import ../../modules/nixos/storage/zfs-layout.nix (import ./disk-inventory.nix))
    ./hdd-spindown.nix
    ./zfs.nix
    ./boot.nix
    ./incus.nix
    ./network.nix
    ../../modules/nixos/networking/uplink.nix
    ../../modules/nixos/networking/policy.nix
    ../../modules/nixos/networking/incus.nix
    ./service-tools.nix
    ../../modules/nixos/base.nix
    ../../modules/nixos/persistence.nix
    ../../modules/nixos/incus.nix
    ../../modules/nixos/incus-backup.nix
    ../../modules/nixos/tailscale.nix
    ../../modules/nixos/incus-tailscale.nix
  ];

  time.timeZone = "Europe/Zurich";
  networking.hostName = "incus-lab";
  # Stable identity for ZFS imports; change this if cloning the host.
  networking.hostId = "1c051ab0";
  system.stateVersion = "26.05";

  services.incusBackup = {
    enable = true;
    package = pkgs.callPackage ../../packages/incus-backup/package.nix { };
    repositoryFile = "/var/lib/incus-backup-credentials/repository";
    passphraseFile = "/var/lib/incus-backup-credentials/passphrase";
    sshKeyFile = "/var/lib/incus-backup-credentials/append-only-key";
    knownHostsFile = "/var/lib/incus-backup-credentials/known-hosts";
  };
}
