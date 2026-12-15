# Release pins shared by every host, service image, check and development shell.
{ appPkgs }:
final: prev:
let
  updateGoPackage =
    package: version: sourceHash: vendorHash:
    package.overrideAttrs (attrs: {
      inherit version vendorHash;
      src = attrs.src.override {
        tag = "v${version}";
        hash = sourceHash;
      };
    });
  rust = final.rust-bin.stable."1.100.1".minimal.override {
    extensions = [
      "rustfmt"
      "clippy"
    ];
  };
in
{
  goToolchain = prev.go_1_27.overrideAttrs (_: {
    version = "1.27.5";
    src = final.fetchurl {
      url = "https://go.dev/dl/go1.27.5.src.tar.gz";
      hash = "sha256-cri6xmlmaxpycG8HA7q/iTbzFhg6/UzcR5rbKlmzR3k=";
    };
  });

  inherit (appPkgs)
    gh
    tailscale
    home-assistant
    redis
    ;
  jre_headless = prev.jdk25_headless;

  gotenberg = prev.gotenberg.override {
    buildGoModule =
      args:
      let
        package = (final.buildGoModule.override { go = final.goToolchain; }) args;
      in
      if package.pname == "lok" then
        updateGoPackage package "0.0.11" "sha256-zwuGA1zPfgteIwRQ7Dt4Rhh4AqKhVUVhw+4vu3BnX0c="
          "sha256-ZMcvoAnp/8D/YEgeDfH04IG8CcMfWG5RPHICSw5BlQg="
      else
        (updateGoPackage package "9.13.1" "sha256-kI/PzzZWrqiJbM2XswQ80UZodFdXKkuv8r/s35IXU7M="
          "sha256-upl7d5tdaARIMkFZeZutp9HYtfIbg0icD31zaq4IFEQ="
        ).overrideAttrs
          (attrs: {
            postPatch =
              final.lib.replaceStrings
                [ "substituteInPlace go.mod --replace-fail 'go 1.27.4' 'go 1.27.3'" ]
                [ "" ]
                attrs.postPatch;
          });
  };

  rustToolchain = rust;
  serviceRustPlatform = final.makeRustPlatform {
    cargo = rust;
    rustc = rust;
  };
}
