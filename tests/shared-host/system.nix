# Experimental boot contract only. No provisioning or production backup access.
{ lib, ... }:
let
  zfs = dataset: {
    device = "fast/host/${dataset}";
    fsType = "zfs";
    neededForBoot = true;
  };
  esp = n: {
    device = "/dev/disk/by-partlabel/disk-nvme${toString n}-ESP";
    fsType = "vfat";
    options = [
      "umask=0077"
      "nofail"
      "x-systemd.device-timeout=5s"
    ];
  };
in
{
  imports = [
    ../../modules/nixos/incus-host
    ../../hosts/incus-lab/hardware-configuration.nix
    ../../hosts/incus-lab/boot.nix
  ];

  fileSystems = {
    "/" = zfs "root";
    "/nix" = zfs "nix";
    "/persist" = zfs "persist";
    "/boot" = esp 0;
    "/boot1" = esp 1;
    "/boot2" = esp 2;
    "/boot3" = esp 3;
  };

  networking.hostName = "";
  environment.persistence."/persist".files = [ "/etc/hostname" ];
  # NixOS requires a non-null option for ZFS. Suppress both generated files.
  networking.hostId = "00000000";
  environment.etc.hostid.source = lib.mkForce "/persist/hostid";
  boot.initrd = {
    availableKernelModules = [
      "virtio_pci"
      "virtio_scsi"
      "virtio_blk"
    ];
    systemd.contents."/etc/hostid".enable = false;
    # Lanzaboote appends this machine's four binary bytes before signing.
    secrets."/etc/hostid" = "/persist/hostid";
    systemd.services.zfs-import-fast = {
      requires = [ "initrd-nixos-copy-secrets.service" ];
      after = [ "initrd-nixos-copy-secrets.service" ];
      unitConfig.AssertFileNotEmpty = "/etc/hostid";
    };
  };

  # Fixed synthetic site policy for this boot experiment.
  lab.incusHost = {
    pools = [
      "fast"
      "bulk"
    ];
    budgets = lib.genAttrs [ "prod" "test" ] (_: {
      memory = "2GiB";
      disk = {
        fast = "4GiB";
        bulk = "4GiB";
      };
    });
    nesting = false;
    render = false;
    virtualMachines = false;
    scheduled = false;
  };
  services.serviceEnrollment = {
    enable = lib.mkForce false;
    service = lib.mkForce null;
  };
  services.incusBackup.enable = lib.mkForce false;
  services.serviceDeployment.sync = false;
  services.incusEvents.enable = false;
}
