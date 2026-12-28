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
  root_size = "32GiB";
  volumes = {
    persist = {
      pool = "fast";
      size = "32GiB";
    };
    data = {
      backup = true;
      pool = "fast";
      size = "1TB";
    };
  };
  nesting = false;
  intel_render = true;
  cpu = "4";
  memory = "6GiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
