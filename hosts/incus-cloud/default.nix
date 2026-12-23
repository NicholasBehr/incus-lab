{ lib, ... }:
{
  imports = [
    ../../modules/nixos/incus-host
    ./storage.nix
    ./network.nix
  ];
  networking.hostName = "incus-cloud";
  networking.hostId = "8d62ce31";
  lab.incusHost = {
    pools = [ "fast" ];
    virtualMachines = false;
    render = false;
    nesting = false;
    scheduled = false;
    workers = 1;
    budgets = {
      prod = {
        # Allow one fenced recovery copy alongside the active Kafka guest.
        memory = "4GiB";
        disk.fast = "80GiB";
      };
      test = {
        memory = "512MiB";
        cpu = 1;
        disk.fast = "4GiB";
      };
    };
  };
  # Stagger the one-hour randomized windows and monthly checks with the lab.
  services.incusBackup = {
    perInstance = {
      verificationWorkers = 1;
      windows = {
        night = "04:45";
        morning = "10:45";
        afternoon = "16:45";
        evening = "22:45";
      };
    };
    verificationSchedule = "*-*-02 06:00:00 Europe/Zurich";
  };
  services.serviceDeployment.syncKinds = [ "kafka" ];
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_scsi"
    "virtio_blk"
    "sd_mod"
    "sr_mod"
  ];
  boot.kernelParams = [
    "console=ttyS0,115200"
    "console=tty0"
  ];
  boot.loader.grub = {
    enable = true;
    device = "/dev/sda";
    efiSupport = true;
    efiInstallAsRemovable = true;
    configurationLimit = 4;
  };
  boot.zfs.devNodes = lib.mkForce "/dev/disk/by-partuuid";
  boot.extraModprobeConfig = "options zfs zfs_arc_max=402653184";
  systemd.services.incus.unitConfig.RequiresMountsFor = [
    "/persist"
    "/var/lib/incus"
  ];
}
