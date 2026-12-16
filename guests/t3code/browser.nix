{
  stdenv,
  lib,
  fetchurl,
  unzip,
  autoPatchelfHook,
  alsa-lib,
  at-spi2-core,
  dbus,
  expat,
  fontconfig,
  glib,
  libgbm,
  libx11,
  libxcb,
  libxcomposite,
  libxdamage,
  libxext,
  libxfixes,
  libxkbcommon,
  libxrandr,
  nspr,
  nss,
  systemd,
}:
stdenv.mkDerivation (finalAttrs: {
  pname = "t3code-chrome-headless-shell";
  # Match the Chrome for Testing version and checksum in the pinned T3 release.
  version = "158.0.8127.88";

  src = fetchurl {
    url = "https://storage.googleapis.com/chrome-for-testing-public/${finalAttrs.version}/linux64/chrome-headless-shell-linux64.zip";
    hash = "sha256-Y0ATM8xYdkW/rup/DJCVizJ9JJJR4jlUpH8wESyiPVs=";
  };
  sourceRoot = "chrome-headless-shell-linux64";
  nativeBuildInputs = [
    autoPatchelfHook
    unzip
  ];
  buildInputs = [
    alsa-lib
    at-spi2-core
    dbus
    expat
    glib
    libgbm
    libx11
    libxcb
    libxcomposite
    libxdamage
    libxext
    libxfixes
    libxkbcommon
    libxrandr
    nspr
    nss
    stdenv.cc.cc.lib
    systemd
  ];
  runtimeDependencies = [ (lib.getLib fontconfig) ];

  dontBuild = true;
  dontStrip = true;
  installPhase = ''
    runHook preInstall
    mkdir -p "$out"
    cp -r . "$out/"
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    "$out/chrome-headless-shell" --version | grep -F "${finalAttrs.version}"
    runHook postInstallCheck
  '';
})
