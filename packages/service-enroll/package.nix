{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  openssh,
}:
serviceRustPlatform.buildRustPackage {
  pname = "service-enroll";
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
  nativeCheckInputs = [ openssh ];
}
