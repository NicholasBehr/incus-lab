{
  target,
  fixture,
  revision,
}:
{
  pkgs,
  modulesPath,
  lib,
  ...
}:
let
  build = target.config.system.build;
  tty = if fixture then "ttyS0" else "tty1";
  installer = pkgs.writeShellScript "install-cloud" ''
    revision=${lib.escapeShellArg revision}
    target=${build.toplevel}
    partition=${build.diskoScript}
    guard=${./guard.py}
    minimumKiB=${if fixture then "4800000" else "15000000"}
    ${builtins.readFile ./install.sh}
  '';
in
{
  imports = [
    (modulesPath + "/installer/netboot/netboot.nix")
    (modulesPath + "/profiles/minimal.nix")
  ];
  networking.hostId = "9fac5231";
  system.stateVersion = "26.11";
  services.openssh.enable = false;
  boot.supportedFilesystems = [ "zfs" ];
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_scsi"
    "sd_mod"
  ];
  boot.kernelParams = [
    "console=tty0"
    "console=ttyS0,115200"
  ];
  boot.extraModprobeConfig = "options zfs zfs_arc_max=268435456";
  netboot.squashfsCompression = "zstd -Xcompression-level 5";
  boot.initrd.compressor = "zstd";
  boot.initrd.compressorArgs = [
    "-1"
    "-T1"
  ];
  environment.systemPackages = [
    pkgs.mkpasswd
    pkgs.python3
    pkgs.nixos-install-tools
  ];
  systemd.services.cloud-install = {
    after = [
      "register-nix-paths.service"
      "systemd-udev-settle.service"
    ];
    requires = [ "register-nix-paths.service" ];
    wantedBy = [ "multi-user.target" ];
    conflicts = [
      "getty@tty1.service"
      "serial-getty@ttyS0.service"
    ];
    before = [
      "getty@tty1.service"
      "serial-getty@ttyS0.service"
    ];
    serviceConfig = {
      ExecStart = installer;
      StandardInput = "tty-force";
      StandardOutput = "tty";
      StandardError = "tty";
      TTYPath = "/dev/${tty}";
      Restart = "no";
    };
  };
}
