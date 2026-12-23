{ lib }:
lib.fileset.toSource {
  root = ../.;
  fileset = lib.fileset.unions [
    ../Cargo.toml
    ../Cargo.lock
    ../service-support
    ../operation-progress
    ./Cargo.toml
    ./src
    ../backup-admin/Cargo.toml
    ../backup-admin/src
    ../backup-guests/Cargo.toml
    ../backup-guests/src
    ../backup-guests/examples
    ../backup-guests/tests
    ../deploy-guest/Cargo.toml
    ../deploy-guest/src
  ];
}
