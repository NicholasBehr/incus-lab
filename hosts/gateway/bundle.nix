{
  pkgs,
  ram,
  gatewayTools,
  gatewayTargets,
  kexec-tools,
  openssl,
  runCommand,
  stdenv,
  zstd,
  zlib,
}:
let
  system = ram.system.build.toplevel;
  # Keep the import a path so read-only flake checks need no extra store copy.
  squash = pkgs.callPackage (pkgs.path + "/nixos/lib/make-squashfs.nix") {
    storeContents = [ system ];
    comp = "zstd -Xcompression-level 12";
  };
in
runCommand "gateway-install-bundle" { } ''
    mkdir -p bundle/lib $out
    cd bundle
    cp ${./VERSION} VERSION
    echo "${gatewayTargets.sda.toplevel}" > system-sda
    echo "${gatewayTargets.vda.toplevel}" > system-vda
    cp -L ${system}/kernel kernel
    cp -L ${system}/initrd initrd
    echo 'init=${system}/init ${toString ram.boot.kernelParams}' > params
    test "$(stat -c %s ${squash})" -le $((535 * 1024 * 1024))
    cp ${squash} nix-store.squashfs
    cp ${gatewayTools}/bin/gateway-install driver
    cp ${openssl.bin}/bin/openssl openssl
    cp -L ${openssl.out}/lib/{libssl.so.3,libcrypto.so.3} ${stdenv.cc.libc}/lib/{libdl.so.2,libpthread.so.0} lib/
    cp ${kexec-tools}/sbin/kexec kexec
    cp -L ${stdenv.cc.libc}/lib/{ld-linux-x86-64.so.2,libc.so.6} ${stdenv.cc.cc.lib}/lib/libgcc_s.so.1 ${zstd.out}/lib/libzstd.so.1 ${zlib}/lib/libz.so.1 lib/
    cat > gateway-install <<'SH'
  #!/bin/sh
  set -eu
  cd "$(dirname "$0")"
  exec ./lib/ld-linux-x86-64.so.2 --library-path ./lib ./driver prepare "$@"
  SH
    chmod +x gateway-install
    sha256sum VERSION system-sda system-vda kernel initrd params nix-store.squashfs kexec openssl > SHA256SUMS
    tar --sort=name --mtime=@1 --owner=0 --group=0 -cf $out/gateway-install.tar .
    cd $out
    sha256sum gateway-install.tar > gateway-install.tar.sha256
''
