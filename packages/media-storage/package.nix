{
  lib,
  acl,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
}:
serviceRustPlatform.buildRustPackage {
  pname = "media-storage";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  GETFACL = "${acl}/bin/getfacl";
  cargoRoot = ".";
  cargoLock.lockFile = ./Cargo.lock;
}
