{ config, lib, ... }:
let
  # Admission budgets, not reservations of physical resources.
  budgets = {
    prod = {
      "limits.memory" = "20GiB";
      "limits.disk.pool.fast" = "2560GiB";
      "limits.disk.pool.bulk" = "8TiB";
    };
    test = {
      "limits.memory" = "6GiB";
      "limits.cpu" = "8";
      "limits.disk.pool.fast" = "512GiB";
      "limits.disk.pool.bulk" = "1TiB";
    };
  };
  homeAssistant = import ../../guests/home-assistant/network.nix;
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
    storage_pools = [
      {
        name = "fast";
        driver = "zfs";
        config.source = "fast/incus";
      }
      {
        name = "bulk";
        driver = "zfs";
        config.source = "bulk/incus";
      }
    ];
    projects =
      map
        (name: {
          inherit name;
          config = budgets.${name} // {
            "features.images" = "true";
            "features.profiles" = "true";
            "features.networks" = "false";
            "features.storage.volumes" = "true";
            restricted = "true";
            "restricted.snapshots" = "allow";
            "restricted.backups" = "allow";
            "restricted.storage-pools.access" = "fast,bulk";
            "restricted.networks.access" =
              if name == "prod" && builtins.hasAttr homeAssistant.bridge config.lab.network.guestBridges then
                "incusbr0,${homeAssistant.bridge}"
              else
                "incusbr0";
            "restricted.devices.nic" = "managed";
            # Share only the host's DRM render node with opt-in containers.
            "restricted.devices.gpu" = "block";
            "restricted.devices.pci" = "block";
            "restricted.devices.unix-char" = "render-only";
            "restricted.devices.disk" = "managed";
            "restricted.containers.privilege" = "unprivileged";
            "restricted.containers.nesting" = "allow";
            "restricted.virtual-machines.nesting" = "allow";
          };
        })
        [
          "prod"
          "test"
        ];
    profiles = [
      (profile "prod" "default" "incusbr0")
      (profile "test" "default" "incusbr0")
      (profile "test" "home-assistant" "incusbr0")
    ]
    ++ lib.optional (builtins.hasAttr homeAssistant.bridge config.lab.network.guestBridges) (
      profile "prod" "home-assistant" homeAssistant.bridge
    );
  };

  # fast is imported in initrd; bulk must be imported before pool creation.
  systemd.services.incus = {
    requires = [ "zfs-import-bulk.service" ];
    after = [ "zfs-import-bulk.service" ];
  };
}
