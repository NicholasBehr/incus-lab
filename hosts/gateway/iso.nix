{
  lib,
  modulesPath,
  gatewayTargets,
  ...
}:
{
  imports = [
    ./platform.nix
    (modulesPath + "/installer/cd-dvd/iso-image.nix")
  ];
  networking.hostName = "gateway-installer";
  networking.useDHCP = false;
  boot.loader.timeout = lib.mkForce 3;
  isoImage.makeEfiBootable = true;
  isoImage.squashfsCompression = "zstd -Xcompression-level 3";
  image.baseName = lib.mkForce "gateway-installer";
  services.getty.autologinUser = "root";
  environment.etc = lib.concatMapAttrs (disk: target: {
    "gateway-system-${disk}".source = target.toplevel;
    "gateway-disko-${disk}".source = target.diskoScript;
  }) gatewayTargets;
}
