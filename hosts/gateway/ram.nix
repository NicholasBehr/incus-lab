{
  config,
  lib,
  pkgs,
  utils,
  gatewayTools,
  ...
}:
let
  storeMount = "${utils.escapeSystemdPath "/sysroot/nix/.ro-store"}.mount";
in
{
  imports = [ ./iso.nix ];
  # Reuse the live system's overlay, with the compressed store held in RAM.
  fileSystems."/iso" = lib.mkForce {
    device = "tmpfs";
    fsType = "tmpfs";
    neededForBoot = true;
    options = [
      "size=640M"
      "mode=0700"
    ];
  };
  boot.initrd.availableKernelModules = [ "ext4" ];
  boot.initrd.systemd.services.gateway-stage = {
    requiredBy = [ storeMount ];
    before = [ storeMount ];
    requires = [ "sysroot-iso.mount" ];
    after = [
      "sysroot-iso.mount"
      "systemd-udev-trigger.service"
    ];
    unitConfig.DefaultDependencies = false;
    path = [
      pkgs.coreutils
      config.boot.initrd.systemd.package.util-linux
    ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${gatewayTools}/bin/gateway-install stage";
    };
  };
  boot.initrd.systemd.storePaths = [ gatewayTools ];
  services.getty.autologinUser = lib.mkForce null;
  services.getty.helpLine = lib.mkForce ''
    Automatic gateway installation. No login needed.
    Wait for the installed gateway to reboot. See the serial console for progress.
  '';
  systemd.services.gateway-install = {
    wantedBy = [ "multi-user.target" ];
    requires = [ "register-nix-paths.service" ];
    after = [ "register-nix-paths.service" ];
    path = [ "/run/current-system/sw" ];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${gatewayTools}/bin/gateway-install install";
      StandardOutput = "journal+console";
      StandardError = "journal+console";
      TimeoutStartSec = "15min";
    };
  };
}
