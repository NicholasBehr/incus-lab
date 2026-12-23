{ pkgs, ... }:
{
  imports = [
    ./core.nix
    ../../modules/nixos/incus-events.nix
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
    package = pkgs.callPackage ../../packages/backup-guests/package.nix { };
    perInstance = {
      enable = true;
      # Operator accepted the Hetzner isolation tests. Each writer must also
      # pass signed enrollment against the pinned account before activation.
      appendOnlyConfirmed = true;
      enrollment.trust = import ./backup-trust.nix;
      # Observe unattended captures and verification before enabling pruning.
      scheduling.enable = true;
      incrementalRotation = true;
      workers = 2;
    };
    maintenance = {
      verification.enable = true;
      pruning.enable = false;
    };
  };
}
