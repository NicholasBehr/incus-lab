{
  schema = 2;
  backup = {
    mode = "scheduled";
    windows = [ "night" ];
    retention.daily = 7;
    retention.weekly = 4;
    retention.monthly = 3;
  };
  instance_type = "container";
  profile = "default";
  root_size = "8GiB";
  volumes = {
    persist = {
      pool = "fast";
      size = "4GiB";
    };
  };
  scratch = "256GiB";
  media.writable = true;
  nesting = false;
  cpu = "2";
  memory = "2GiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
