# Check the ZFS topology and verify that invalid disk inventories are rejected.
# Evaluate with: nix-instantiate --eval --strict tests/storage-layout.nix
{
  lib ? (import <nixpkgs> { }).lib,
}:
let
  layout = import ../modules/nixos/storage/zfs-layout.nix;
  nvmeIds = map (n: "/dev/test-fast${toString n}") (lib.range 0 3);
  hddIds = map (n: "/dev/test-bulk${toString n}") (lib.range 0 2);
  config =
    (layout {
      inherit nvmeIds hddIds;
      espSize = "256M";
    })
      { inherit lib; };
  disks = config.disko.devices.disk;
  production = (layout (import ../hosts/incus-lab/disk-inventory.nix)) { inherit lib; };
  pools = config.disko.devices.zpool;
  rejects =
    args: !(builtins.tryEval (builtins.deepSeq ((layout args) { inherit lib; }) true)).success;
in
assert builtins.all (n: disks."nvme${toString n}".device == builtins.elemAt nvmeIds n) (
  lib.range 0 3
);
assert builtins.all (n: disks."hdd${toString n}".device == builtins.elemAt hddIds n) (
  lib.range 0 2
);
assert production.disko.devices.disk.nvme0.content.partitions.ESP.size == "2G";
assert production.disko.devices.zpool.fast.mode.topology.vdev == pools.fast.mode.topology.vdev;
assert disks.nvme0.device == builtins.elemAt nvmeIds 0;
assert disks.nvme3.device == builtins.elemAt nvmeIds 3;
assert disks.hdd2.device == builtins.elemAt hddIds 2;
assert disks.nvme0.content.partitions.ESP.size == "256M";
assert
  pools.fast.mode.topology.vdev == [
    {
      mode = "mirror";
      members = [
        "nvme0"
        "nvme1"
      ];
    }
    {
      mode = "mirror";
      members = [
        "nvme2"
        "nvme3"
      ];
    }
  ];
assert pools.bulk.mode == "raidz1";
assert pools.fast.datasets."host/root".postCreateHook == "zfs snapshot fast/host/root@blank";
assert rejects {
  nvmeIds = [ ];
  inherit hddIds;
};
assert rejects {
  inherit nvmeIds;
  hddIds = [ ];
};
assert rejects {
  inherit nvmeIds;
  hddIds = [
    (builtins.head nvmeIds)
    "/dev/a"
    "/dev/b"
  ];
};
assert rejects {
  inherit nvmeIds;
  hddIds = [
    "relative-device"
    "/dev/a"
    "/dev/b"
  ];
};
true
