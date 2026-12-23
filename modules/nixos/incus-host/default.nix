{ config, pkgs, ... }:
let
  cfg = config.lab.incusHost;
in
{
  imports = [
    ./zfs.nix
    ../incus-events.nix
    ./options.nix
    ./platform.nix
    (
      args@{ config, ... }:
      {
        config = import ./projects.nix args config.lab.incusHost;
      }
    )
    ../networking/uplink.nix
    ../networking/policy.nix
    ../networking/incus.nix
    ./service-tools.nix
    ../base.nix
    ../persistence.nix
    ../incus.nix
    ../backup-guests.nix
    ../tailscale.nix
    ../incus-tailscale.nix
  ];

  time.timeZone = "Europe/Zurich";
  system.stateVersion = "26.11";
  services.incusBackup = {
    enable = true;
    package = pkgs.callPackage ../../../packages/backup-guests/package.nix { };
    perInstance = {
      enable = true;
      # Operator accepted the Hetzner isolation tests. Each writer must also
      # pass signed enrollment against the pinned account before activation.
      appendOnlyConfirmed = true;
      enrollment.trust = (import ./backup-trust.nix) // {
        host = config.networking.hostName;
      };
      # Observe unattended captures and verification before enabling pruning.
      scheduling.enable = cfg.scheduled;
      incrementalRotation = cfg.scheduled;
      inherit (cfg) workers;
    };
    maintenance = {
      verification.enable = cfg.scheduled;
      pruning.enable = false;
    };
  };
}
