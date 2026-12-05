{
  stdenv,
  fetchurl,
  patchelf,
  lib,
}:
stdenv.mkDerivation (final: {
  pname = "t3-headless";
  version = "0.1.13";
  src = fetchurl {
    url = "https://github.com/pingdotgg/t3code/releases/download/v${final.version}/t3-${final.version}-linux-x64.tar.gz";
    hash = "sha256-ZOD4RG0/YYsVfU5aCmgIqzyL8aGz5E6rMQDlVL4F5dc=";
  };
  nativeBuildInputs = [ patchelf ];
  dontConfigure = true;
  dontBuild = true;
  dontStrip = true;
  installPhase = ''
    mkdir -p "$out/libexec/t3" "$out/bin"
    cp -R t3 client lib node_modules resource-monitor "$out/libexec/t3/"
    for exe in "$out/libexec/t3/t3" "$out/libexec/t3/resource-monitor/linux-x64/t3-resource-monitor"; do
      if patchelf --print-interpreter "$exe" >/dev/null 2>&1; then
        patchelf --set-interpreter "$(cat "$NIX_CC/nix-support/dynamic-linker")" \
          --set-rpath '${lib.makeLibraryPath [ stdenv.cc.cc ]}:$ORIGIN/lib' "$exe"
      fi
    done
    ln -s ../libexec/t3/t3 "$out/bin/t3"
  '';
  doInstallCheck = true;
  installCheckPhase = ''
    HOME="$TMPDIR" "$out/bin/t3" --version | grep -F ${final.version}
  '';
  meta.platforms = [ "x86_64-linux" ];
})
