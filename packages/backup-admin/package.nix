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
    exec ${python3.interpreter} -P ${../backup-protocol/compact.py} "$@"
  '';
in
rustPlatform.buildRustPackage {
  pname = "backup-admin";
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
  ADMIN_ENROLL = "${../backup-protocol}/workstation.py";
  ADMIN_DRILL = ./drill.py;
  nativeBuildInputs = [ makeWrapper ];
  postInstall = ''
    makeWrapper ${python3.interpreter} $out/bin/backup \
      --add-flags "-IS ${../backup-protocol}/console.py" \
      --set BACKUP_ADMIN_BINARY "$out/bin/backup-admin" \
      --set BACKUP_ADMIN_COMPACT ${compact} \
      --prefix PATH : ${
        lib.makeBinPath [
          age
          openssh
          borgbackup
          coreutils
          python3
        ]
      }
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
    python3 -ISB ${../../tests/backup-protocol.py} ${../backup-protocol}
    BACKUP_ADMIN_BINARY="$out/bin/backup-admin" python3 -ISB ${../../tests/backup-console.py} ${../backup-protocol}
    python3 -ISB ${../../tests/deployment-console.py} ${../backup-protocol}
    admin=$out/bin/backup-admin
    admin="$admin" bash ${./check.sh}
  '';
  meta.mainProgram = "backup-admin";
}
