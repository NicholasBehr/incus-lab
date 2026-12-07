{ rustPlatform, borgbackup }:
rustPlatform.buildRustPackage {
  pname = "incus-backup";
  version = "0.1.0";
  src = ./.;
  cargoLock.lockFile = ./Cargo.lock;
  nativeCheckInputs = [ borgbackup ];
}
