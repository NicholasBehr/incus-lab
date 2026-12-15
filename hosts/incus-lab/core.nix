# Host policy shared by the bare-metal system and its VM workshop instance.
{ ... }:
{
  imports = [
    ./zfs.nix
    ./incus.nix
    ./network.nix
    ../../modules/nixos/networking/uplink.nix
    ../../modules/nixos/networking/policy.nix
    ../../modules/nixos/networking/incus.nix
    ./service-tools.nix
    ../../modules/nixos/base.nix
    ../../modules/nixos/persistence.nix
    ../../modules/nixos/incus.nix
    ../../modules/nixos/backup-guests.nix
    ../../modules/nixos/tailscale.nix
    ../../modules/nixos/incus-tailscale.nix
  ];

  time.timeZone = "Europe/Zurich";
  system.stateVersion = "26.11";
}
