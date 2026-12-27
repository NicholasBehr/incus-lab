{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
}:
serviceRustPlatform.buildRustPackage {
  pname = "guest-scratch";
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
  cargoRoot = "guest-scratch";
  buildAndTestSubdir = "guest-scratch";
  cargoLock.lockFile = ./Cargo.lock;
}
