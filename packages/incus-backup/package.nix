{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  borgbackup,
}:
serviceRustPlatform.buildRustPackage {
  pname = "incus-backup";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
      ./examples
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  nativeCheckInputs = [ borgbackup ];
}
