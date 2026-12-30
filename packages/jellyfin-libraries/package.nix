{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
}:
serviceRustPlatform.buildRustPackage {
  pname = "jellyfin-libraries";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  cargoRoot = ".";
  cargoLock.lockFile = ./Cargo.lock;
}
