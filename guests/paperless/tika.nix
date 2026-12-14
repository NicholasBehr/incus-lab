# Use Apache's complete server distribution; this is a native Java service, with no OCI
# runtime or Maven dependency downloads at guest startup.
{
  lib,
  stdenvNoCC,
  fetchurl,
  makeWrapper,
  jre_headless,
  unzip,
  enableGui ? false,
  enableOcr ? false,
}:
assert !enableGui && !enableOcr;
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "tika-server";
  version = "4.3.0";
  src = fetchurl {
    urls = [
      "https://downloads.apache.org/tika/${finalAttrs.version}/tika-server-standard-${finalAttrs.version}.zip"
      "https://archive.apache.org/dist/tika/${finalAttrs.version}/tika-server-standard-${finalAttrs.version}.zip"
    ];
    hash = "sha256-OltVmf9XDMtc/9E6jSvaFcTo9spG8J9D3NVfwu2lxnQ=";
  };
  dontUnpack = true;
  nativeBuildInputs = [
    makeWrapper
    unzip
  ];
  installPhase = ''
    mkdir -p $out/share/tika
    unzip -q $src -d $out/share/tika
    makeWrapper ${jre_headless}/bin/java $out/bin/tika-server \
      --prefix PATH : ${lib.makeBinPath [ jre_headless ]} \
      --add-flags "-jar $out/share/tika/tika-server-standard-${finalAttrs.version}.jar"
  '';
  meta = {
    description = "Apache Tika document text extraction server";
    homepage = "https://tika.apache.org/";
    license = lib.licenses.asl20;
    sourceProvenance = [ lib.sourceTypes.binaryBytecode ];
    mainProgram = "tika-server";
    platforms = lib.platforms.linux;
  };
})
