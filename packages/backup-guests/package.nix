{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  borgbackup,
  openssh,
  makeWrapper,
  coreutils,
}:
serviceRustPlatform.buildRustPackage {
  pname = "backup-guests";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
      ./examples
      ../service-support
    ];
  };
  cargoRoot = "backup-guests";
  buildAndTestSubdir = "backup-guests";
  cargoLock.lockFile = ./Cargo.lock;
  nativeCheckInputs = [
    borgbackup
    openssh
  ];
  nativeBuildInputs = [ makeWrapper ];
  postInstall = ''
    wrapProgram $out/bin/backup-guests --prefix PATH : ${
      lib.makeBinPath [
        borgbackup
        openssh
        coreutils
      ]
    }
  '';
}
