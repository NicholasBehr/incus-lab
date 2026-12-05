let
  # Admission budgets, not reservations of physical resources.
  budgets = {
    prod = {
      "limits.memory" = "16GiB";
      "limits.disk.pool.fast" = "2TiB";
      "limits.disk.pool.bulk" = "8TiB";
    };
    test = {
      "limits.memory" = "6GiB";
      "limits.cpu" = "8";
      "limits.disk.pool.fast" = "512GiB";
      "limits.disk.pool.bulk" = "1TiB";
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
            "restricted.networks.access" = "incusbr0";
            "restricted.devices.nic" = "managed";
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
    profiles =
      map
        (project: {
          inherit project;
          name = "default";
          config = {
            "security.secureboot" = if project == "prod" then "true" else "false";
            "security.nesting" = "false";
            "limits.cpu" = "2";
            "limits.memory" = "2GiB";
            "snapshots.schedule" = if project == "prod" then "@daily" else "";
            "snapshots.expiry" = if project == "prod" then "7d" else "1d";
            "snapshots.schedule.stopped" = "true";
          };
          devices = {
            eth0 = {
              type = "nic";
              name = "eth0";
              network = "incusbr0";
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
        })
        [
          "prod"
          "test"
        ];
  };

  # fast is imported in initrd; bulk must be imported before pool creation.
  systemd.services.incus = {
    requires = [ "zfs-import-bulk.service" ];
    after = [ "zfs-import-bulk.service" ];
  };
}
