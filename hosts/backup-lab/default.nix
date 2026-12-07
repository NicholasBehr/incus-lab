# Disposable NixOS Incus host for backup integration tests. This host lives
# only as a VM in the outer Incus test project; its inner prod is synthetic.
{
  lib,
  modulesPath,
  pkgs,
  ...
}:
{
  imports = [
    (modulesPath + "/virtualisation/incus-virtual-machine.nix")
    ../../modules/nixos/incus.nix
    ../../modules/nixos/incus-backup.nix
    ../../modules/nixos/networking/incus.nix
    ../incus-lab/incus.nix
  ];

  networking.hostName = "incus-backup-lab";
  networking.hostId = "bacc001a";
  networking.nftables.enable = true;
  time.timeZone = "Europe/Zurich";
  system.stateVersion = "26.05";
  boot.supportedFilesystems = [ "zfs" ];

  # The real host preseed uses existing fast/incus and bulk/incus datasets.
  # Incus creates these two loop-backed ZFS pools on this VM's disposable disk.
  virtualisation.incus.preseed.storage_pools = lib.mkForce [
    {
      name = "fast";
      driver = "zfs";
      config.size = "8GiB";
    }
    {
      name = "bulk";
      driver = "zfs";
      config.size = "4GiB";
    }
  ];

  # There is no boot-time bulk import: Incus creates both lab pools itself.
  systemd.services.incus = {
    requires = lib.mkForce [ "apparmor.service" ];
    after = lib.mkForce [ "apparmor.service" ];
  };

  # Host /persist is deliberately out of the service archive boundary. The
  # disk image keeps lab state without the production root-rollback mechanism.
  environment.persistence."/persist".enable = lib.mkForce false;
  environment.systemPackages = with pkgs; [
    borgbackup
    cargo
    findutils
    jq
    rustc
    zfs
  ];

  services.incusBackup.enable = false;
}
