{
  system.stateVersion = "26.11";
  documentation.enable = false;
  boot.kernelParams = [
    "console=tty0"
    "console=ttyS0,115200n8"
  ];
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_scsi"
    "sd_mod"
    "sr_mod"
    "ahci"
    "nvme"
  ];
  virtualisation.incus.agent.enable = true;
  # On provider VMs the Incus guest channel is absent. The agent loader
  # includes a udev trigger for the port if it appears later in boot.
  systemd.services.incus-agent.unitConfig.ConditionPathExists =
    "/dev/virtio-ports/org.linuxcontainers.incus";
  services.openssh.enable = false;
}
