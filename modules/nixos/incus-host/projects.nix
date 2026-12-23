{ config, lib, ... }:
site:
let
  inherit (site)
    pools
    budgets
    render
    nesting
    virtualMachines
    radio
    ;
  profile = project: name: network: {
    inherit project name;
    config = {
      "security.secureboot" = if project == "prod" then "true" else "false";
      "security.nesting" = "false";
      "limits.cpu" = "2";
      "limits.memory" = "2GiB";
      "snapshots.schedule" = "";
    };
    devices = {
      eth0 = {
        type = "nic";
        name = "eth0";
        inherit network;
        "security.ipv4_filtering" = "true";
        "security.ipv6_filtering" = "true";
      };
      root = {
        type = "disk";
        path = "/";
        pool = "fast";
        size = "32GiB";
      };
    };
  };
in
{
  virtualisation.incus.preseed = {
    storage_pools = map (name: {
      inherit name;
      driver = "zfs";
      config.source = "${name}/incus";
    }) pools;
    projects =
      map
        (name: {
          inherit name;
          config =
            # An absent key preserves an old preseed limit. Empty resets it.
            (lib.mapAttrs' (
              pool: size: lib.nameValuePair "limits.disk.pool.${pool}" (if size == null then "" else size)
            ) budgets.${name}.disk)
            // lib.optionalAttrs (budgets.${name} ? cpu && budgets.${name}.cpu != null) {
              "limits.cpu" = toString budgets.${name}.cpu;
            }
            // lib.optionalAttrs (!virtualMachines) { "limits.virtual-machines" = "0"; }
            // {
              "limits.memory" = budgets.${name}.memory;
              "features.images" = "true";
              "features.profiles" = "true";
              "features.networks" = "false";
              "features.storage.volumes" = "true";
              restricted = "true";
              "restricted.snapshots" = "allow";
              "restricted.backups" = "allow";
              "restricted.storage-pools.access" = lib.concatStringsSep "," pools;
              "restricted.networks.access" =
                if name == "prod" && radio != null && builtins.hasAttr radio config.lab.network.guestBridges then
                  "incusbr0,${radio}"
                else
                  "incusbr0";
              "restricted.devices.nic" = "managed";
              # Share only the host's DRM render node with opt-in containers.
              "restricted.devices.gpu" = "block";
              "restricted.devices.pci" = "block";
              "restricted.devices.unix-char" = if render then "render-only" else "block";
              "restricted.devices.disk" = "managed";
              "restricted.containers.privilege" = "unprivileged";
              "restricted.containers.nesting" = if nesting then "allow" else "block";
              "restricted.virtual-machines.nesting" = if nesting then "allow" else "block";
            };
        })
        [
          "prod"
          "test"
        ];
    profiles = [
      (profile "prod" "default" "incusbr0")
      (profile "test" "default" "incusbr0")
    ]
    ++ lib.optional (radio != null) (profile "test" "home-assistant" "incusbr0")
    ++ lib.optional (radio != null && builtins.hasAttr radio config.lab.network.guestBridges) (
      profile "prod" "home-assistant" radio
    );
  };

  # fast is imported in initrd; bulk must be imported before pool creation.
  systemd.services.incus = lib.mkIf (builtins.elem "bulk" pools) {
    requires = [ "zfs-import-bulk.service" ];
    after = [ "zfs-import-bulk.service" ];
  };
}
