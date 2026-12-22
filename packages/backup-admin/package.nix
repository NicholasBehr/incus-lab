{
  rustPlatform,
  lib,
  openssh,
  age,
  borgbackup,
  coreutils,
  python3,
  makeWrapper,
  writeShellScript,
}:
let
  compact = writeShellScript "backup-admin-compact" ''
    export PYTHONNOUSERSITE=1
    export PYTHONPATH=${lib.escapeShellArg "${borgbackup}/${python3.sitePackages}:${python3.pkgs.makePythonPath borgbackup.propagatedBuildInputs}"}
    exec ${python3.interpreter} -P ${./borg_compact.py} "$@"
  '';
in
rustPlatform.buildRustPackage {
  pname = "backup-admin";
  version = "0.1.0";
  src = import ../service-manager/source.nix { inherit lib; };
  cargoRoot = ".";
  buildAndTestSubdir = "backup-admin";
  cargoLock.lockFile = ../Cargo.lock;
  nativeBuildInputs = [ makeWrapper ];
  postInstall = ''
    makeWrapper $out/bin/backup-admin $out/bin/backup --add-flags "--console"
    makeWrapper $out/bin/backup $out/bin/deploy --add-flags "--deployment"
    wrapProgram $out/bin/backup-admin --set BACKUP_ADMIN_COMPACT ${compact} --prefix PATH : ${
      lib.makeBinPath [
        age
        openssh
        borgbackup
        coreutils
        python3
      ]
    }
  '';
  doInstallCheck = true;
  installCheckPhase = ''
    $out/bin/deploy --help
    $out/bin/backup --help
    $out/bin/backup-admin doctor
    $out/bin/backup-admin self-test
    export PATH="${
      lib.makeBinPath [
        age
        openssh
        borgbackup
        coreutils
        python3
      ]
    }:$PATH"
    export BACKUP_ADMIN_COMPACT=${compact}
    echo yes | $out/bin/backup-admin compact --rehearse
    admin=$out/bin/backup-admin
    admin="$admin" bash ${./check.sh}
  '';
  meta.mainProgram = "backup-admin";
}
