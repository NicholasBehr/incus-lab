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

  networking = {
    hostName = "incus-backup-lab";
    hostId = "bacc001a";
    nftables.enable = true;
  };
  time.timeZone = "Europe/Zurich";
  system.stateVersion = "26.05";
  boot.supportedFilesystems = [ "zfs" ];

  virtualisation.incus.preseed = {
    # The real host preseed uses existing fast/incus and bulk/incus datasets.
    # Incus creates these two loop-backed ZFS pools on this VM's disposable disk.
    storage_pools = lib.mkForce [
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

    # The outer test project's bridge uses 10.77.0.0/24. Give the nested
    # synthetic services a distinct network so the VM keeps its default route.
    networks = lib.mkForce [
      {
        name = "incusbr0";
        type = "bridge";
        config = {
          "ipv4.address" = "10.78.0.1/24";
          "ipv4.nat" = "true";
          "ipv6.address" = "fd77:1ab1::1/64";
          "ipv6.nat" = "true";
          "ipv6.dhcp.stateful" = "true";
          "dns.mode" = "none";
          "raw.dnsmasq" =
            "no-resolv\nserver=1.1.1.1\nserver=9.9.9.9\nserver=2606:4700:4700::1111\nserver=2620:fe::fe";
        };
      }
    ];
  };

  # There is no boot-time bulk import: Incus creates both lab pools itself.
  systemd.services.incus = {
    requires = lib.mkForce [ "apparmor.service" ];
    after = lib.mkForce [ "apparmor.service" ];
  };

  # Host /persist is deliberately out of the service archive boundary. The
  # disk image keeps lab state without the production root-rollback mechanism.
  environment = {
    persistence."/persist".enable = lib.mkForce false;
    systemPackages = with pkgs; [
      borgbackup
      cargo
      findutils
      gcc
      jq
      rustc
      zfs
    ];
  };

  services.incusBackup.enable = false;
}
