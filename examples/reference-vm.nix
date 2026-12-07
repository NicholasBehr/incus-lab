{
  imports = [
    (import ./reference-service.nix {
      name = "reference-vm";
      instanceType = "virtual-machine";
    })
  ];
  networking.hostName = "reference-vm";
}
