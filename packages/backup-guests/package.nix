{
  lib,
  rustPlatform,
  serviceRustPlatform ? rustPlatform,
  borgbackup,
  openssh,
  age,
  makeWrapper,
  coreutils,
  tzdata,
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
  enrollment = lib.fileset.toSource {
    root = ../backup-protocol;
    fileset = lib.fileset.unions [
      ../backup-protocol/host.py
      ../backup-protocol/protocol.py
    ];
  };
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
  ENROLLMENT_HOST = writeShellScript "backup-guests-enrollment" ''
    export PATH="${
      lib.makeBinPath [
        borgbackup
        age
        openssh
        coreutils
      ]
    }:$PATH"
    exec ${python3.interpreter} -IS ${enrollment}/host.py "$@"
  '';
  BACKUP_BBR = writeShellScript "backup-guests-bbr" ''
    exec ${python3.interpreter} -IS ${./src/bbr.py} "$@"
  '';
  BORG_SUPERVISOR = writeShellScript "backup-guests-borg-supervisor" ''
    exec ${python3.interpreter} -IS ${./src/borg_supervisor.py} "$@"
  '';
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
    # systemd services and deploy-guest start with a minimal environment.
    wrapProgram $out/bin/backup-guests --set TZDIR ${tzdata}/share/zoneinfo --prefix PATH : ${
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
