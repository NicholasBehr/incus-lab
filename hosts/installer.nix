# Offline host recovery media. No disk writes or enrollment on boot.
{ name, targets }:
{
  lib,
  modulesPath,
  pkgs,
  ...
}:
{
  imports = [
    (modulesPath + "/installer/cd-dvd/iso-image.nix")
  ];
  networking.hostName = "${name}-installer";
  networking.useDHCP = false;
  services.openssh.enable = false;
  boot.loader.timeout = lib.mkForce 3;
  boot.kernelParams = lib.mkDefault [
    "console=tty0"
    "console=ttyS0,115200n8"
  ];
  isoImage.makeEfiBootable = true;
  isoImage.squashfsCompression = "zstd -Xcompression-level 3";
  image.baseName = lib.mkForce "${name}-installer";
  services.getty.autologinUser = "root";
  system.stateVersion = "26.11";
  documentation.enable = false;
  environment.systemPackages = [ pkgs.nixos-install-tools ];
  environment.etc = lib.concatMapAttrs (profile: target: {
    "${name}-system-${profile}".source = target.toplevel;
    "${name}-disko-${profile}".source = target.diskoScript;
  }) targets;
}
