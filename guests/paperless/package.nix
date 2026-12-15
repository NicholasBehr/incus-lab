# Native Paperless v3 package. The Python metadata/lock are copied verbatim from
# the same upstream release; uv2nix retains its exact CPU-wheel dependencies.
{
  lib,
  stdenv,
  fetchFromGitHub,
  fetchPnpmDeps,
  pnpmConfigHook,
  pnpm_10,
  nodejs,
  dart-sass,
  python314,
  pyproject-nix,
  uv2nix,
  pyproject-build-systems,
  callPackage,
  makeWrapper,
  gettext,
  ghostscript_headless,
  imagemagickBig,
  jbig2enc,
  optipng,
  pngquant,
  qpdf,
  tesseract5,
  poppler-utils,
  unpaper,
  zbar,
  gnupg,
  libpq,
  file,
  ...
}:
let
  version = "3.6.0";
  src = fetchFromGitHub {
    owner = "paperless-ngx";
    repo = "paperless-ngx";
    tag = "v${version}";
    hash = "sha256-ik7ZOmIJqUtYzCqt6P6IlkGeeRZFXUm/Lirsf7whXYI=";
  };
  # Keep unrelated repository edits out of the package and its dependencies.
  pythonMetadata = builtins.path {
    path = ./python;
    name = "paperless-python-lock";
  };
  workspace = uv2nix.lib.workspace.loadWorkspace {
    workspaceRoot = pythonMetadata;
  };
  pythonSet = (callPackage pyproject-nix.build.packages { python = python314; }).overrideScope (
    lib.composeManyExtensions [
      pyproject-build-systems.overlays.wheel
      (workspace.mkPyprojectOverlay { sourcePreference = "wheel"; })
      (final: prev: {
        langdetect = prev.langdetect.overrideAttrs (old: {
          nativeBuildInputs =
            (old.nativeBuildInputs or [ ]) ++ final.resolveBuildSystem { setuptools = [ ]; };
        });
        psycopg-c = prev.psycopg-c.overrideAttrs (old: {
          buildInputs = (old.buildInputs or [ ]) ++ [ libpq ];
        });
      })
    ]
  );
  pythonEnv = pythonSet.mkVirtualEnv "paperless-python-${version}" {
    paperless-ngx = [
      "postgres"
      "webserver"
    ];
  };
  runtimePath = lib.makeBinPath [
    ghostscript_headless
    (imagemagickBig.override { ghostscript = ghostscript_headless; })
    jbig2enc
    optipng
    pngquant
    qpdf
    tesseract5
    poppler-utils
    unpaper
    gnupg
  ];
  frontend = stdenv.mkDerivation (finalAttrs: {
    pname = "paperless-ngx-frontend";
    inherit version;
    src = src + "/src-ui";
    pnpmDeps = fetchPnpmDeps {
      pnpm = pnpm_10;
      inherit (finalAttrs) pname version src;
      fetcherVersion = 3;
      hash = "sha256-U/3HtnjL/hEFFaX7961HVKrgIRO1XOanixziPvmMfEA=";
    };
    nativeBuildInputs = [
      nodejs
      pnpm_10
      pnpmConfigHook
    ];
    NG_CLI_ANALYTICS = "false";
    # Keep Angular builds within the 4 GiB development guest's memory budget.
    NG_BUILD_MAX_WORKERS = "1";
    NODE_OPTIONS = "--max-old-space-size=1536";
    preBuild = ''
      # The npm bundled ELF interpreter is unavailable in the Nix sandbox.
      substituteInPlace node_modules/.pnpm/sass-embedded@*/node_modules/sass-embedded/dist/lib/src/compiler-path.js \
        --replace-fail 'compilerCommand = (() => {' 'compilerCommand = (() => { return ["${lib.getExe dart-sass}"];'
    '';
    buildPhase = ''
      runHook preBuild
      pnpm run build --configuration production
      runHook postBuild
    '';
    installPhase = ''
      mkdir -p $out
      cp -r ../src/documents/static/frontend $out/frontend
    '';
  });
in
stdenv.mkDerivation {
  pname = "paperless-ngx";
  inherit version src;
  patches = [ ./conversion-services.patch ];
  nativeBuildInputs = [
    makeWrapper
    gettext
  ];
  buildPhase = ''
    runHook preBuild
    # Refuse a release update that forgot to refresh the locked Python metadata.
    cmp ${pythonMetadata}/pyproject.toml pyproject.toml
    cmp ${pythonMetadata}/uv.lock uv.lock
    export PYTHONPATH="$PWD/src"
    export PAPERLESS_DATA_DIR="$TMPDIR/data"
    export PAPERLESS_MEDIA_ROOT="$TMPDIR/media"
    export PAPERLESS_STATICDIR="$PWD/static"
    export PAPERLESS_SECRET_KEY=synthetic-build-only
    export LD_LIBRARY_PATH="${
      lib.makeLibraryPath [
        file
        zbar
      ]
    }"
    mkdir -p "$PAPERLESS_DATA_DIR" "$PAPERLESS_MEDIA_ROOT"
    ${pythonEnv}/bin/python src/manage.py collectstatic --clear --no-input
    ${pythonEnv}/bin/python src/manage.py compilemessages
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p $out/lib/paperless-ngx $out/bin
    cp -r src static LICENSE $out/lib/paperless-ngx/
    cp -r ${frontend}/frontend $out/lib/paperless-ngx/static/
    makeWrapper ${pythonEnv}/bin/python $out/bin/paperless-ngx \
      --add-flags "$out/lib/paperless-ngx/src/manage.py" \
      --prefix PYTHONPATH : "$out/lib/paperless-ngx/src" \
      --prefix PATH : "${runtimePath}" \
      --prefix LD_LIBRARY_PATH : "${
        lib.makeLibraryPath [
          file
          zbar
        ]
      }"
    for program in celery granian; do
      makeWrapper ${pythonEnv}/bin/$program $out/bin/$program \
        --prefix PYTHONPATH : "$out/lib/paperless-ngx/src" \
        --prefix PATH : "${runtimePath}" \
        --prefix LD_LIBRARY_PATH : "${
          lib.makeLibraryPath [
            file
            zbar
          ]
        }"
    done
    runHook postInstall
  '';
  passthru = {
    inherit frontend pythonEnv tesseract5;
    # NixOS evaluates these defaults; our units use the locked environment's wrappers.
    python = python314;
    dependencies = [
      (
        pythonEnv
        // {
          pythonModule = python314;
          requiredPythonModules = [ ];
        }
      )
    ];
  };
  propagatedBuildInputs = [ ];
  meta = {
    description = "Scan, index and archive documents";
    homepage = "https://docs.paperless-ngx.com/";
    license = lib.licenses.gpl3Only;
    platforms = [ "x86_64-linux" ];
    mainProgram = "paperless-ngx";
  };
}
