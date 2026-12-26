{ ... }:
{
  imports = [
    ../../modules/nixos/incus-host
    ./network.nix
    ./hardware-configuration.nix
    (import ../../modules/nixos/storage/zfs-layout.nix (import ./disk-inventory.nix))
    ./hdd-spindown.nix
    ./boot.nix
  ];

  lab.incusHost = import ./site.nix;
  zramSwap = {
    algorithm = "zstd";
    enable = true;
    memoryMax = 8 * 1024 * 1024 * 1024;
    priority = 100;
  };
  networking.hostName = "incus-lab";
  # Stable identity for ZFS imports; change this if cloning the host.
  networking.hostId = "1c051ab0";

  services.serviceDeployment.sync = true;
  services.incusEvents.enable = true;
  environment.persistence."/persist".directories = [
    {
      directory = "/var/lib/incus-event-keys";
      user = "incus-events";
      group = "incus-events";
      mode = "0700";
    }
  ];
}
