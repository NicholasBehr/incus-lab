{ modulesPath, ... }:
{
  imports = [
    (modulesPath + "/virtualisation/incus-virtual-machine.nix")
    (import ./reference-service.nix {
      name = "reference-vm";
      instanceType = "virtual-machine";
    })
  ];
  networking.hostName = "reference-vm";
}
