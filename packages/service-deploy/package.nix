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
  backup = callPackage ../incus-backup/package.nix { };
in
serviceRustPlatform.buildRustPackage {
  pname = "service-deploy";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ../incus-backup/Cargo.toml
      ../incus-backup/src
    ];
  };
  buildAndTestSubdir = "service-deploy";
  cargoRoot = "service-deploy";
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
        borgbackup
        openssh
        zfs
        util-linux
      ]
    }
  '';
}
