{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  pkg-config,
  rdkafka,
  openssl,
  sqlite,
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
  # Keep the broker control plane out of publisher and observer closures.
  outputs = [
    "out"
    "broker"
    "observer"
  ];
  postInstall = ''
    ln -s event-publisher "$out/bin/events"
    mkdir -p "$broker/bin" "$observer/bin"
    mv "$out/bin/kafka-admin" "$out/bin/kafka-enrollment" "$broker/bin/"
    mv "$out/bin/observe" "$out/bin/observe-enroll" "$observer/bin/"
  '';
  meta.mainProgram = "events";
  nativeBuildInputs = [ pkg-config ];
  buildInputs = [
    rdkafka
    openssl
    sqlite
  ];
}
