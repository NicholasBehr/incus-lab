{ hosts, lib }:
let
  lab = hosts.incus-lab.config;
  cloud = hosts.incus-cloud.config;
  seed = cfg: cfg.virtualisation.incus.preseed;
  pools = cfg: map (p: p.name) (seed cfg).storage_pools;
  policies = cfg: map (p: p.config) (seed cfg).projects;
  bridge = cfg: cfg.lab.network.guestBridges.incusbr0;
  requires = cfg: cfg.systemd.services.incus.requires;
  prod = (lib.findFirst (p: p.name == "prod") null (seed cloud).projects).config;
  testProfile = lib.findFirst (p: p.project == "test") null (seed cloud).profiles;
  manifest = cfg: builtins.fromJSON cfg.environment.etc."incus-host.json".text;
in
assert lab.networking.hostId != cloud.networking.hostId;
assert (bridge lab).ipv4 != (bridge cloud).ipv4 && (bridge lab).ipv6 != (bridge cloud).ipv6;
assert
  lab.boot.lanzaboote.enable && builtins.length lab.boot.lanzaboote.extraEfiSysMountPoints == 3;
assert lab.services.incusBackup.perInstance.scheduling.enable;
assert
  (pools lab) == [
    "fast"
    "bulk"
  ];
assert builtins.elem "zfs-import-bulk.service" (requires lab);
assert (manifest lab).render && (manifest lab).virtualMachines;
assert lib.all (
  p: p."restricted.storage-pools.access" == "fast,bulk" && p ? "limits.disk.pool.bulk"
) (policies lab);
assert prod."limits.memory" == "4GiB";
assert prod."limits.disk.pool.fast" == "80GiB";
assert lib.hasInfix "zfs_arc_max=402653184" cloud.boot.extraModprobeConfig;
assert testProfile.config."limits.cpu" == "1";
assert testProfile.config."limits.memory" == "512MiB";
assert testProfile.devices.root.size == "4GiB";
assert (pools cloud) == [ "fast" ];
assert (manifest cloud).profiles == [ "default" ];
assert !(manifest cloud).render && !(manifest cloud).virtualMachines;
assert lib.all (
  p:
  p."restricted.storage-pools.access" == "fast"
  && p."limits.virtual-machines" == "0"
  && !(p ? "limits.disk.pool.bulk")
  && p."restricted.containers.nesting" == "block"
  && p."restricted.devices.unix-char" == "block"
) (policies cloud);
assert !(builtins.elem "zfs-import-bulk.service" (requires cloud));
assert cloud.boot.zfs.extraPools == [ ];
assert builtins.attrNames cloud.disko.devices.disk == [ "system" ];
assert builtins.attrNames cloud.disko.devices.zpool == [ "fast" ];
assert cloud.services.serviceDeployment.syncKinds == [ "kafka" ];
assert !cloud.services.incusBackup.perInstance.scheduling.enable;
assert
  cloud.services.incusBackup.verificationSchedule != lab.services.incusBackup.verificationSchedule;
assert cloud.services.incusBackup.perInstance.workers == 1;
assert cloud.services.incusBackup.perInstance.verificationWorkers == 1;
assert lib.all
  (
    window:
    cloud.services.incusBackup.perInstance.windows.${window}
    != lab.services.incusBackup.perInstance.windows.${window}
  )
  [
    "night"
    "morning"
    "afternoon"
    "evening"
  ];
assert !cloud.services.openssh.enable && cloud.services.serviceTailscale.ssh;
assert cloud.lab.network.guestIPv4TCPExceptions == [ ];
assert lib.hasInfix ''oifname { "incusbr0" } udp dport 41641 accept''
  cloud.networking.nftables.tables.lab-boundary.content;
assert cloud.boot.initrd.systemd.services.reset-root.requiredBy == [ "sysroot.mount" ];
assert cloud.fileSystems."/persist".neededForBoot;
assert cloud.services.incusBackup.perInstance.enrollment.trust.host == "incus-cloud";
true
