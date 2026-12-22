{
  lib,
  callPackage,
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
  manager = callPackage ../service-manager/package.nix { };
  manifestModule = writeTextDir "borg_manifest.py" (builtins.readFile ./src/borg_manifest.py);
  progressModule = writeTextDir "borg_progress.py" (builtins.readFile ./src/borg_progress.py);
  borgPath = lib.escapeShellArg "${progressModule}:${manifestModule}:${borgbackup}/${python3.sitePackages}:${python3.pkgs.makePythonPath borgbackup.propagatedBuildInputs}";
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
  src = import ../service-manager/source.nix { inherit lib; };
  cargoRoot = ".";
  buildAndTestSubdir = "backup-guests";
  cargoLock.lockFile = ../Cargo.lock;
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
    exec ${manager}/bin/service-host "$@"
  '';
  BACKUP_BBR = "${manager}/bin/backup-bbr";
  BORG_SUPERVISOR = "${manager}/bin/backup-borg-supervisor";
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
  postCheck = ''
    ${python3.interpreter} -B ${./tests/test_progress.py} ${progressModule}
  '';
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
