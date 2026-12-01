{
  virtualisation.incus.preseed.storage_pools = [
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

  # fast is imported in initrd; bulk must be imported before pool creation.
  systemd.services.incus = {
    requires = [ "zfs-import-bulk.service" ];
    after = [ "zfs-import-bulk.service" ];
  };
}
