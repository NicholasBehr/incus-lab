{
  host = {
    type = "zfs_fs";
    options.mountpoint = "none";
  };
  "host/root" = {
    type = "zfs_fs";
    mountpoint = "/";
    options.mountpoint = "legacy";
    # Taken before installation; reset only this dataset on boot.
    postCreateHook = "zfs snapshot fast/host/root@blank";
  };
  "host/nix" = {
    type = "zfs_fs";
    mountpoint = "/nix";
    options.mountpoint = "legacy";
  };
  "host/persist" = {
    type = "zfs_fs";
    mountpoint = "/persist";
    options.mountpoint = "legacy";
  };
  incus = {
    type = "zfs_fs";
    options.mountpoint = "none";
  };
}
