{
  rustPlatform,
  lib,
  writeText,
  age,
  openssh,
  callPackage,
}:
let
  plans = import ../deployment-contract { inherit lib; };
  inventory = lib.mapAttrs (_: plan: plan.provisioning) plans;
in
rustPlatform.buildRustPackage {
  pname = "provision-demo";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  INDEX_PUBLISHER = lib.getExe (callPackage ../../packages/provision-index/package.nix { });
  DEMO_AGE = "${age}/bin";
  DEMO_OPENSSH = "${openssh}";
  DEMO_INVENTORY = writeText "synthetic-inventory.json" (builtins.toJSON inventory);
  doInstallCheck = true;
  installCheckPhase = ''
    $out/bin/provision-demo physical
    $out/bin/provision-demo documents
    $out/bin/provision-demo archive
    $out/bin/provision-demo --walkthrough
    $out/bin/provision-demo --distribution
  '';
  meta.mainProgram = "provision-demo";
}
