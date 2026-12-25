{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  pkg-config,
  rdkafka,
  openssl,
}:
serviceRustPlatform.buildRustPackage {
  pname = "event-publisher";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./contract
      ./schemas
      ../operation-progress
    ];
  };
  cargoRoot = "event-publisher";
  buildAndTestSubdir = "event-publisher";
  cargoLock.lockFile = ./Cargo.lock;
  postInstall = "ln -s event-publisher $out/bin/events";
  meta.mainProgram = "events";
  nativeBuildInputs = [ pkg-config ];
  buildInputs = [
    rdkafka
    openssl
  ];
}
