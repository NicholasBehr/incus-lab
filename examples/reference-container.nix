{
  imports = [
    (import ./reference-service.nix {
      name = "reference-container";
      instanceType = "container";
    })
  ];
  boot.isContainer = true;
  networking.hostName = "reference-container";
}
