{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  borgbackup,
  openssh,
  makeWrapper,
  coreutils,
  git,
  nix,
  incus,
  systemd,
  util-linux,
  zfs,
  python3,
  writeShellScript,
  writeTextDir,
}:
let
  manifestModule = writeTextDir "borg_manifest.py" (builtins.readFile ./src/borg_manifest.py);
  borgPath = lib.escapeShellArg "${manifestModule}:${borgbackup}/${python3.sitePackages}:${python3.pkgs.makePythonPath borgbackup.propagatedBuildInputs}";
  adapter =
    name: script:
    writeShellScript "backup-guests-borg-${name}" ''
      export PYTHONNOUSERSITE=1
      export PYTHONPATH=${borgPath}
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
  BORG_CREATE_HELPER = adapter "create" ./src/borg_manifest.py;
  BORG_WORKER = writeShellScript "backup-guests-borg-worker" ''
    if [ "$1" = serve ]; then
      export PYTHONNOUSERSITE=1
      export PYTHONPATH=${borgPath}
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
        git
        nix
        incus
        systemd
        util-linux
        zfs
      ]
    }
  '';
}
