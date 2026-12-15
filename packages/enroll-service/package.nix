{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  openssh,
}:
serviceRustPlatform.buildRustPackage {
  pname = "enroll-service";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ../service-support
    ];
  };
  cargoRoot = "enroll-service";
  buildAndTestSubdir = "enroll-service";
  cargoLock.lockFile = ./Cargo.lock;
  nativeCheckInputs = [ openssh ];
}
