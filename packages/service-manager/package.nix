{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  openssh,
  age,
  borgbackup,
}:
serviceRustPlatform.buildRustPackage {
  pname = "service-host";
  version = "0.1.0";
  src = import ./source.nix { inherit lib; };
  cargoRoot = ".";
  buildAndTestSubdir = "service-manager";
  cargoLock.lockFile = ../Cargo.lock;
  buildFeatures = [ "host" ];
  checkFeatures = [ "host" ];
  nativeCheckInputs = [
    openssh
    age
    borgbackup
  ];
  postInstall = ''
    for name in gateway enroll-relay bbr borg-supervisor; do
      ln -s service-host "$out/bin/backup-$name"
    done
  '';
}
