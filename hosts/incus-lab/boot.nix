{
  config,
  lib,
  pkgs,
  lanzaboote,
  ...
}:
{
  boot = {
    initrd.systemd.enable = true;
    loader = {
      systemd-boot.enable = lib.mkForce false;
      efi.canTouchEfiVariables = false;
      efi.efiSysMountPoint = "/boot";
      # Lanzaboote 1.2.0's multi-ESP hook does not stop on intermediate
      # failures. Fail immediately so a later success cannot mask a stale ESP.
      external.installHook = lib.mkForce (
        pkgs.writeShellScript "secure-boot-install" ''
          set -euo pipefail
          export PATH=${config.systemd.package}/lib/systemd:$PATH
          ${lib.concatMapStringsSep "\n"
            (path: ''
              ${config.boot.lanzaboote.installCommand} \
                --public-key=${lib.escapeShellArg (toString config.boot.lanzaboote.publicKeyFile)} \
                --private-key=${lib.escapeShellArg (toString config.boot.lanzaboote.privateKeyFile)} \
                ${lib.escapeShellArg path} /nix/var/nix/profiles/system-*-link
            '')
            [
              "/boot"
              "/boot1"
              "/boot2"
              "/boot3"
            ]
          }
        ''
      );
    };
    lanzaboote = {
      enable = true;
      pkiBundle = "/persist/secureboot";
      configurationLimit = 5;
      extraEfiSysMountPoints = [
        "/boot1"
        "/boot2"
        "/boot3"
      ];
      # Refuse all bootloader writes unless every expected ESP is mounted on
      # the configured device. The host still boots with an absent ESP.
      package = pkgs.writeShellScriptBin "lzbt" ''
        ${lib.concatMapStringsSep "\n"
          (path: ''
            actual="$(${pkgs.util-linux}/bin/findmnt -rn -M ${lib.escapeShellArg path} -o SOURCE)"
            test -n "$actual" && test "$(${pkgs.coreutils}/bin/readlink -f "$actual")" = "$(${pkgs.coreutils}/bin/readlink -f ${
              lib.escapeShellArg config.fileSystems.${path}.device
            })" || {
              echo "Expected EFI partition is not mounted at ${path}" >&2
              exit 1
            }
          '')
          [
            "/boot"
            "/boot1"
            "/boot2"
            "/boot3"
          ]
        }
        exec ${lib.getExe lanzaboote.packages.${pkgs.stdenv.hostPlatform.system}.lzbt} "$@"
      '';
    };
    zfs = {
      devNodes = "/dev/disk/by-id";
      extraPools = [ "bulk" ];
      forceImportRoot = false;
      forceImportAll = false;
    };
  };

  assertions = [
    {
      assertion = !config.boot.lanzaboote.measuredBoot.enable;
      message = "The multi-ESP install hook does not support measured boot";
    }
  ];

  environment = {
    systemPackages = [ pkgs.sbctl ];
    etc."sbctl/sbctl.conf".source = (pkgs.formats.yaml { }).generate "sbctl.conf" {
      keydir = "/persist/secureboot/keys";
      guid = "/persist/secureboot/GUID";
      files_db = "/persist/secureboot/files.db";
      bundles_db = "/persist/secureboot/bundles.db";
    };
  };

  services.zfs.autoScrub.enable = true;

  boot.initrd.systemd.services.reset-root = {
    description = "Reset the disposable root dataset";
    requires = [ "zfs-import-fast.service" ];
    after = [ "zfs-import-fast.service" ];
    requiredBy = [ "sysroot.mount" ];
    before = [ "sysroot.mount" ];
    unitConfig.DefaultDependencies = false;
    serviceConfig.Type = "oneshot";
    # Fail closed if the pristine snapshot is missing. Never recurse into
    # persistent or Incus datasets, and never destroy dependent clones.
    script = ''
      ${config.boot.zfs.package}/bin/zfs rollback fast/host/root@blank
    '';
  };
}
