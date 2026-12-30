# Evaluate each profile in a separate process on memory-constrained builders.
{ profile }:
let
  repo = builtins.getFlake "path:${toString ../..}";
  inherit (repo.inputs)
    nixpkgs
    disko
    impermanence
    lanzaboote
    ;
  inherit (nixpkgs) lib;
  system = "x86_64-linux";
  plans = import ../deployment-contract { inherit lib; };
  layout =
    (lib.nixosSystem {
      inherit system;
      modules = [
        disko.nixosModules.disko
        (import ../../modules/nixos/storage/zfs-layout.nix plans.${profile}.install.zfs)
        { system.stateVersion = "26.11"; }
      ];
    }).config;
  host =
    (lib.nixosSystem {
      inherit system;
      specialArgs = { inherit lanzaboote; };
      modules = [
        impermanence.nixosModules.impermanence
        lanzaboote.nixosModules.lanzaboote
        ./system.nix
      ];
    }).config;
  inherit (host.system) build;
  inherit (host.boot) initrd;
  zfsImport = initrd.systemd.services.zfs-import-fast;
in
assert lib.all (
  mount:
  let
    expected = layout.fileSystems.${mount};
    actual = host.fileSystems.${mount};
  in
  actual.device == expected.device && actual.fsType == expected.fsType
) (builtins.attrNames host.fileSystems);
assert builtins.attrNames layout.fileSystems == builtins.attrNames host.fileSystems;
assert host.environment.etc.hostid.source == "/persist/hostid";
assert initrd.secrets."/etc/hostid" == "/persist/hostid";
assert host.fileSystems."/persist".neededForBoot;
assert host.fileSystems."/nix".neededForBoot;
assert !initrd.systemd.contents."/etc/hostid".enable;
assert host.boot.loader.supportsInitrdSecrets && host.boot.lanzaboote.enable;
assert builtins.elem "initrd-nixos-copy-secrets.service" zfsImport.requires;
assert builtins.elem "initrd-nixos-copy-secrets.service" zfsImport.after;
assert !host.boot.zfs.forceImportRoot && !host.boot.zfs.forceImportAll;
assert !host.services.incusBackup.enable && !host.services.serviceDeployment.sync;
{
  report = {
    installer = layout.system.build.diskoScript.drvPath;
    system = build.toplevel.outPath;
    derivation = build.toplevel.drvPath;
    initrd = build.initialRamdisk.outPath;
    appender = build.initialRamdiskSecretAppender.outPath;
  };
  bootInputs = [
    build.initialRamdisk
    build.initialRamdiskSecretAppender
    host.boot.kernelPackages.kernel
    nixpkgs.legacyPackages.${system}.qemu_kvm
  ];
}
