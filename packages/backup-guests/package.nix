{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  borgbackup,
  openssh,
  makeWrapper,
  coreutils,
  python3,
  writeShellScript,
}:
let
  removal = writeShellScript "backup-guests-borg-remove" ''
    export PYTHONNOUSERSITE=1
    export PYTHONPATH=${lib.escapeShellArg "${borgbackup}/${python3.sitePackages}:${python3.pkgs.makePythonPath borgbackup.propagatedBuildInputs}"}
    exec ${python3.interpreter} ${./src/borg_remove.py} "$@"
  '';
in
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
  BORG_REMOVE_HELPER = removal;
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
