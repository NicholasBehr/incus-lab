# Data only: all persistent volumes use independent fast/ZFS filesystems.
{
  schema = 2;
  upgrade = {
    mode = "automatic";
    allow = "minor";
  };
  backup = {
    mode = "scheduled";
    windows = [ "night" ];
    retention.daily = 7;
    retention.weekly = 4;
    retention.monthly = 3;
  };
  instance_type = "container";
  profile = "default";
  root_size = "16GiB";
  volumes = {
    persist = {
      pool = "fast";
      size = "16GiB";
    };
    data = {
      backup = true;
      pool = "fast";
      size = "100GiB";
    };
  };
  nesting = false;
  cpu = "2";
  memory = "4GiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
