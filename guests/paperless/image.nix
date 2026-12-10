# Stream the closure directly into the image instead of copying the entire Nix
# store closure into a second staging tree (important for OCR/Office packages).
{ pkgs, system }:
let
  closure = pkgs.closureInfo { rootPaths = [ system ]; };
in
pkgs.runCommand "paperless-container-image"
  {
    __structuredAttrs = true;
    nativeBuildInputs = [
      pkgs.gnutar
      pkgs.xz
    ];
    unsafeDiscardReferences.out = true;
  }
  ''
    mkdir -p root/{sbin,etc,proc,sys,dev} $out/tarball
    ln -s ${system}/init root/sbin/init
    ln -s ${system}/etc/os-release root/etc/os-release
    cp ${closure}/registration root/nix-path-registration
    sed 's|^/||' ${closure}/store-paths > paths
    tar --sort=name --mtime=@1 --owner=0 --group=0 --numeric-owner \
      -c -C "$PWD/root" . -C / --verbatim-files-from -T "$PWD/paths" \
      | xz -T2 -0 > $out/tarball/rootfs.tar.xz
  ''
