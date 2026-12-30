{
  lib,
  sqlite,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
}:
serviceRustPlatform.buildRustPackage {
  pname = "jellyfin-events";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  nativeCheckInputs = [ sqlite ];
  cargoRoot = ".";
  cargoLock.lockFile = ./Cargo.lock;
}
