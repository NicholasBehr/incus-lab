{
  callPackage,
  lib,
  stdenv,
  stdenvNoCC,
  fetchurl,
  autoPatchelfHook,
  makeWrapper,
}:

stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "t3code-server";
  version = "0.1.16";

  # Package the upstream Linux CLI archive intact. It contains the server,
  # web client, native modules and resource monitor.
  src = fetchurl {
    url = "https://github.com/pingdotgg/t3code/releases/download/v${finalAttrs.version}/t3-${finalAttrs.version}-linux-x64.tar.gz";
    hash = "sha256-8bp+86ZAEmz9/9Mo4t28PWNKolEYmInxCyJCpIHUE8o=";
  };

  sourceRoot = "t3-${finalAttrs.version}-linux-x64";
  nativeBuildInputs = [
    autoPatchelfHook
    makeWrapper
  ];
  buildInputs = [ stdenv.cc.cc.lib ];
  # These are optional musl and GPU bindings in the upstream archive. The
  # glibc CPU path used by the server is patched and checked normally.
  autoPatchelfIgnoreMissingDeps = [
    "libc.musl-x86_64.so.1"
    "libvulkan.so.1"
  ];
  dontBuild = true;
  dontStrip = true;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/libexec/t3code" "$out/bin"
    cp -r . "$out/libexec/t3code/"
    makeWrapper "$out/libexec/t3code/t3" "$out/bin/t3code"
    runHook postInstall
  '';

  preFixup = ''
    addAutoPatchelfSearchPath "$out/libexec/t3code/lib"
  '';

  passthru.previewBrowser = callPackage ./browser.nix { };

  meta = {
    description = "T3 Code stable headless server and bundled web client";
    homepage = "https://github.com/pingdotgg/t3code";
    license = lib.licenses.mit;
    mainProgram = "t3code";
    platforms = [ "x86_64-linux" ];
  };
})
