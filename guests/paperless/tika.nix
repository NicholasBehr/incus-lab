# Use Apache's versioned server jar; this is a native Java service, with no OCI
# runtime or Maven dependency downloads at guest startup.
{
  lib,
  stdenvNoCC,
  fetchurl,
  makeWrapper,
  jre_headless,
  enableGui ? false,
  enableOcr ? false,
}:
assert !enableGui && !enableOcr;
stdenvNoCC.mkDerivation {
  pname = "tika-server";
  version = "3.4.0";
  src = fetchurl {
    # Maven Central occasionally rate limits CI runners; fetchurl tries each
    # URL in order and verifies the same fixed hash for every mirror.
    urls = [
      "https://maven-central.storage-download.googleapis.com/maven2/org/apache/tika/tika-server-standard/3.4.0/tika-server-standard-3.4.0.jar"
      "https://archive.apache.org/dist/tika/3.4.0/tika-server-standard-3.4.0.jar"
      "https://repo.maven.apache.org/maven2/org/apache/tika/tika-server-standard/3.4.0/tika-server-standard-3.4.0.jar"
    ];
    hash = "sha256-3oKpLdAdswGeY3XZliHPCO6qoHNKUTC4uvG3dGpJvj0=";
  };
  dontUnpack = true;
  nativeBuildInputs = [ makeWrapper ];
  installPhase = ''
    install -Dm644 $src $out/share/tika/tika-server.jar
    makeWrapper ${jre_headless}/bin/java $out/bin/tika-server \
      --prefix PATH : ${lib.makeBinPath [ jre_headless ]} \
      --add-flags "-jar $out/share/tika/tika-server.jar"
  '';
  meta = {
    description = "Apache Tika document text extraction server";
    homepage = "https://tika.apache.org/";
    license = lib.licenses.asl20;
    sourceProvenance = [ lib.sourceTypes.binaryBytecode ];
    mainProgram = "tika-server";
    platforms = lib.platforms.linux;
  };
}
