{
  type = "zpool";
  options.ashift = "12";
  rootFsOptions = {
    mountpoint = "none";
    compression = "zstd";
    atime = "off";
    xattr = "sa";
    acltype = "posixacl";
  };
}
