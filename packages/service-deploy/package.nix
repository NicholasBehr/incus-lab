{
  lib,
  rustPlatform,
  makeWrapper,
  incus,
  gh,
  git,
  nix,
  coreutils,
  unzip,
  gnutar,
  systemd,
  gzip,
  xz,
  callPackage,
}:
let
  backup = callPackage ../incus-backup/package.nix { };
in
rustPlatform.buildRustPackage {
  pname = "service-deploy";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  nativeBuildInputs = [ makeWrapper ];
  postInstall = ''
    wrapProgram $out/bin/service-deploy --set PATH ${
      lib.makeBinPath [
        incus
        gh
        git
        nix
        coreutils
        unzip
        gnutar
        systemd
        gzip
        xz
        backup
      ]
    }
  '';
}
