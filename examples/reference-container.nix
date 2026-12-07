{ modulesPath, ... }:
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    (import ./reference-service.nix {
      name = "reference-container";
      instanceType = "container";
    })
  ];
  boot.isContainer = true;
  networking.hostName = "reference-container";
}
