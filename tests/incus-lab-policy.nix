{ host, lib }:
let
  lab = host.config;
  seed = lab.virtualisation.incus.preseed;
  manifest = builtins.fromJSON lab.environment.etc."incus-host.json".text;
  prod = lib.findFirst (p: p.name == "prod") null seed.projects;
  testProject = lib.findFirst (p: p.name == "test") null seed.projects;
  guests = map (kind: import (../guests + "/${kind}/deployment.nix")) [
    "home-assistant"
    "immich"
    "jellyfin"
    "kafka"
    "nextcloud"
    "paperless"
    "t3code"
  ];
  gib = size: lib.toInt (lib.removeSuffix "GiB" size);
  automatic = lab.environment.etc;
in
assert
  lab.boot.lanzaboote.enable && builtins.length lab.boot.lanzaboote.extraEfiSysMountPoints == 3;
assert lab.services.serviceDeployment.sync;
assert lab.zramSwap.enable && lab.zramSwap.algorithm == "zstd";
assert lab.zramSwap.memoryMax == 8 * 1024 * 1024 * 1024 && lab.zramSwap.priority == 100;
assert lib.all (guest: builtins.elem guest.volumes.persist.pool manifest.pools) guests;
assert
  lib.foldl' builtins.add 0 (map (guest: gib guest.memory) guests) <= gib prod.config."limits.memory";
assert prod.config."limits.memory" == "32GiB";
assert (import ../guests/t3code/deployment.nix).memory == "8GiB";
assert
  prod.config."limits.disk.pool.fast" == "2560GiB" && prod.config."limits.disk.pool.bulk" == "8TiB";
assert testProject.config."limits.memory" == "12GiB" && testProject.config."limits.cpu" == "8";
assert
  testProject.config."limits.disk.pool.fast" == "512GiB"
  && testProject.config."limits.disk.pool.bulk" == "1TiB";
assert lab.services.incusBackup.perInstance.scheduling.enable;
assert lab.services.incusBackup.perInstance.enrollment.trust.host == "incus-lab";
assert automatic ? "incus-automatic-host" && automatic ? "incus-automatic-guests";
assert lab.systemd.services ? "incus-host-auto@" && lab.systemd.services ? incus-host-resume;
assert
  map (p: p.name) seed.storage_pools == [
    "fast"
    "bulk"
  ];
assert builtins.elem "zfs-import-bulk.service" lab.systemd.services.incus.requires;
assert manifest.render && manifest.virtualMachines;
assert lib.all (
  p: p.config."restricted.storage-pools.access" == "fast,bulk" && p.config ? "limits.disk.pool.bulk"
) seed.projects;
assert lib.all (
  p:
  p.config."limits.cpu" == "2" && p.config."limits.memory" == "2GiB" && p.devices.root.size == "32GiB"
) seed.profiles;
true
