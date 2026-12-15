{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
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
  borgbackup,
  openssh,
  zfs,
  util-linux,
  callPackage,
}:
let
  backup = callPackage ../backup-guests/package.nix { };
in
serviceRustPlatform.buildRustPackage {
  pname = "deploy-guest";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ../backup-guests/Cargo.toml
      ../service-support
      ../backup-guests/src
    ];
  };
  buildAndTestSubdir = "deploy-guest";
  cargoRoot = "deploy-guest";
  cargoLock.lockFile = ./Cargo.lock;
  nativeBuildInputs = [ makeWrapper ];
  postInstall = ''
    wrapProgram $out/bin/deploy-guest --set PATH ${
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
        borgbackup
        openssh
        zfs
        util-linux
      ]
    }
  '';
}
