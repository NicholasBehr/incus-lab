{
  pkgs,
  system,
  mkSystem,
  host,
  fixture ? false,
  revision,
}:
let
  purpose = if fixture then "test" else "pilot";
  target =
    if fixture then
      host.extendModules {
        modules = [
          ({ lib, ... }: {
            virtualisation.incus.agent.enable = true;
            services.incusBackup.enable = lib.mkForce false;
            networking.hostName = lib.mkForce "cloud-fixture";
          })
        ];
      }
    else
      host;
  installer = mkSystem {
    inherit system;
    modules = [ (import ./default.nix { inherit target fixture revision; }) ];
  };
  build = installer.config.system.build;
in
assert revision == "development" || builtins.match "[0-9a-f]{40}([0-9a-f]{24})?" revision != null;
pkgs.runCommand "incus-cloud-installer" { } ''
  mkdir -p "$out"
  work=$(mktemp -d)
  cp -L ${build.kexecTree}/{bzImage,initrd.gz} "$work/"
  echo 'init=${build.toplevel}/init ${builtins.toString installer.config.boot.kernelParams} incus.release=${purpose}-${revision}' > "$work/cmdline"
  tar -C "$work" --sort=name --mtime=@1 --owner=0 --group=0 -cf "$out/installer.tar" bzImage initrd.gz cmdline
''
