{ pkgs, backupLab }:
let
  testHost = backupLab.extendModules {
    modules = [
      {
        nixpkgs.overlays = [
          (_final: previous: {
            virtiofsd = previous.writeShellScriptBin "virtiofsd" ''
              printf '%s\n' "$@"
            '';
          })
        ];
      }
    ];
  };
  wrapper = builtins.head testHost.config.systemd.services.incus.path;
in
pkgs.runCommand "exclusive-virtiofs" { } ''
  wrapper=${wrapper}/bin/virtiofsd
  base=/var/lib/incus/devices/prod_hostlab-restore-virtual-machine
  for device in persist data persist--data; do
    output=$("$wrapper" --cache=never --shared-dir="$base/disk.$device.$device")
    test "$(printf '%s\n' "$output" | head -1)" = --allow-mmap
  done
  for directory in "$base/disk.external.data" "$base-other/disk.persist.persist" /tmp/shared; do
    output=$("$wrapper" --cache=never --shared-dir="$directory")
    test "$(printf '%s\n' "$output" | head -1)" = --cache=never
  done
  test "$("$wrapper" --version)" = --version
  touch "$out"
''
