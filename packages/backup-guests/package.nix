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
  adapter =
    name: script:
    writeShellScript "backup-guests-borg-${name}" ''
      export PYTHONNOUSERSITE=1
      export PYTHONPATH=${lib.escapeShellArg "${borgbackup}/${python3.sitePackages}:${python3.pkgs.makePythonPath borgbackup.propagatedBuildInputs}"}
      exec ${python3.interpreter} ${script} "$@"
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
  BORG_WORKER = writeShellScript "backup-guests-borg-worker" ''
    if [ "$1" = serve ]; then
      export PYTHONNOUSERSITE=1
      export PYTHONPATH=${lib.escapeShellArg "${borgbackup}/${python3.sitePackages}:${python3.pkgs.makePythonPath borgbackup.propagatedBuildInputs}"}
      exec ${python3.interpreter} -P ${./src/borg_worker.py} "$@" ${./src/borg_read.py} ${./src/borg_remove.py}
    fi
    exec ${python3.interpreter} -IS ${./src/borg_worker.py} "$@"
  '';
  BORG_REMOVE_HELPER = adapter "remove" ./src/borg_remove.py;
  BORG_RECOVERY_HELPER = adapter "recovery" ./src/borg_recovery.py;
  BORG_READ_HELPER = adapter "read" ./src/borg_read.py;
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
