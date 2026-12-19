{
  lib,
  stdenv,
  fetchFromGitHub,
  runCommand,
  cacert,
  curl,
  jq,
  makeWrapper,
  nodejs_26,
  glib,
  vips,
  perl,
  jellyfin-ffmpeg,
  immich-ml,
  immich,
  python3Packages,
  fetchurl,
  autoPatchelfHook,
}:
let
  version = "4.0.0";
  src = fetchFromGitHub {
    owner = "immich-app";
    repo = "immich";
    tag = "v${version}";
    hash = "sha256-NfzI++Jtn06baiAoOML4N89Tne2g+TMTPY5U9a+haHo=";
  };
  # Use upstream's prebuilt Node addons and web bundle. Select only the
  # application files from the linux/amd64 release, never its OS or runtime.
  # ghcr.io/immich-app/immich-server:v4.0.0, manifest
  # sha256:be19f9297929c2cc44693ec9740d58ea005bdbd18b3de9a60e63716c62e1550b
  layer =
    name: sha256:
    runCommand "immich-${version}-${name}.tar.gz"
      {
        outputHash = sha256;
        outputHashAlgo = "sha256";
        nativeBuildInputs = [
          cacert
          curl
          jq
        ];
        url = "https://ghcr.io/v2/immich-app/immich-server/blobs/sha256:${sha256}";
      }
      ''
        bearer=$(${curl}/bin/curl -fsSL 'https://ghcr.io/token?scope=repository:immich-app/immich-server:pull' | ${jq}/bin/jq -er .token)
        curl -fL --retry 3 -H "Authorization: Bearer $bearer" "$url" -o "$out"
      '';
  layers = [
    (layer "server" "7e3201f3e40269d9954b0734597ac21e569abc2d05f86bb33589d00e1e0ff608")
    (layer "web" "3cb7b2e9ab9e5dc2ac0028cfd973704c48c3d5bf6c2004caf1fbca9734b07df1")
    (layer "geodata" "8e2aff90a3052458d375b8b787bbef29a6b9c5bb073986f702599cbff976a8b0")
    (layer "plugins" "9f23775e6b061c33bb364e5ae3be33cb4990c0a6c22284a416af4f80ec0d81ba")
    (layer "manifest" "c7a42879fd0cb4105a2a6842c7d843555322e15e68cd303b94c7cfef4fe71da8")
  ];
  # native-core uses vips_unlimited_set, introduced after the OS pin.
  nativeVips =
    (vips.override {
      withDevDoc = false;
      withIntrospection = false;
    }).overrideAttrs
      {
        version = "8.19.0";
        src = fetchFromGitHub {
          owner = "libvips";
          repo = "libvips";
          rev = "137905684a6826c2a52430a5e513f87f52c524a6";
          hash = "sha256-MewSnGtSq1WLfosLmZuaPaVgxe3cvpbLbj5ULmP1K9M=";
        };
      };
  # Use the release's locked wheel. The OS package's test-only OpenEXR
  # dependency requires a newer Python build backend than this NixOS pin.
  pillowJxl = python3Packages.buildPythonPackage {
    pname = "pillow-jxl-plugin";
    version = "1.3.8";
    format = "wheel";
    src = fetchurl {
      url = "https://files.pythonhosted.org/packages/24/25/0903ba5a4c8d948df9217e48182ff7d872098ddf86fe512402569f4041cc/pillow_jxl_plugin-1.3.8-cp314-cp314-manylinux_2_17_x86_64.manylinux2014_x86_64.whl";
      sha256 = "70b881a40737c647a24270b73cd3f506dd16d634202e5214cb492f9270bd1b02";
    };
    nativeBuildInputs = [ autoPatchelfHook ];
    buildInputs = [ stdenv.cc.cc.lib ];
    dependencies = with python3Packages; [
      packaging
      pillow
    ];
    pythonImportsCheck = [ "pillow_jxl" ];
  };
  # Match the model runtime commit in machine-learning/pyproject.toml.
  machine-learning =
    (immich-ml.override {
      immich = {
        inherit version src;
        inherit (immich) meta;
      };
    }).overridePythonAttrs
      (old: {
        # NixOS ONNX Runtime advertises OpenVINO even in a CPU-only guest.
        # Keep the normal discovery path for upstream's simulated device tests.
        postPatch = old.postPatch + ''
          substituteInPlace immich_ml/sessions/ort.py \
            --replace-fail 'import ctypes' $'import ctypes\nimport os' \
            --replace-fail 'available_providers = set(ort.get_available_providers())' \
              'available_providers = {"CPUExecutionProvider"} if os.getenv("IMMICH_CPU_ONLY") == "1" else set(ort.get_available_providers())'
        '';
        dependencies = map (
          dep: if dep.pname == "pillow-jxl-plugin" then pillowJxl else dep
        ) old.dependencies;
        passthru = old.passthru // {
          immich-model = old.passthru.immich-model.overrideAttrs {
            version = "0.2.0";
            src = fetchFromGitHub {
              owner = "immich-app";
              repo = "ml-models";
              rev = "0de5234e6cc35ebc24edf6251e151df784559cb9";
              hash = "sha256-uTMvd6ST0pC2IRWGv/GB/c6bYlklrCEIGLyRcc4aR60=";
            };
          };
        };
      });
in
stdenv.mkDerivation {
  pname = "immich";
  inherit version src;
  passthru = { inherit machine-learning; };
  nativeBuildInputs = [
    makeWrapper
    jq
  ];
  dontBuild = true;
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/lib"
    for archive in ${lib.escapeShellArgs layers}; do
      tar xf "$archive" -C "$out/lib"
    done
    mv "$out/lib/usr/src/app/server" "$out/lib/server"
    cd "$out/lib/server"
    jq -e '.version == "${version}"' package.json
    substituteInPlace dist/services/database-backup.service.js \
      --replace-fail '/usr/lib/postgresql/''${databaseMajorVersion}/bin/' ""
    # Start workers after SystemConfigService initializes the ML client.
    # Retry only per-asset inference jobs on temporary worker outages.
    patch -p1 --fuzz=0 < ${./queue-readiness.patch}
    find node_modules -name '*.node' \( -name '*x64-gnu.node' -o -name better_sqlite3.node -o -path '*/linux-x64/bcrypt.glibc.node' \) \
      -exec patchelf --set-rpath "${
        lib.makeLibraryPath [
          glib
          nativeVips
          stdenv.cc.cc.lib
        ]
      }" {} \;
    ${nodejs_26}/bin/node -e 'require("@immich/native-core"); require("@immich/walkrs"); require("bcrypt")'
    for executable in server immich-admin; do
      flags=()
      if [[ $executable == immich-admin ]]; then flags+=(--add-flags immich-admin); fi
      makeWrapper ${lib.getExe nodejs_26} "$out/bin/$executable" \
        --add-flags "$out/lib/server/dist/main.js" "''${flags[@]}" \
        --chdir "$out/lib/server" --set NODE_ENV production \
        --set IMMICH_BUILD_DATA "$out/lib/build" \
        --suffix PATH : "${
          lib.makeBinPath [
            jellyfin-ffmpeg
            perl
          ]
        }"
    done
    runHook postInstall
  '';
  meta = {
    mainProgram = "server";
    platforms = [ "x86_64-linux" ];
    inherit (immich.meta) license;
  };
}
