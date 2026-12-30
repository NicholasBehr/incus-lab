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
  };
  instance_type = "container";
  profile = "default";
  root_size = "8GiB";
  volumes.persist = {
    pool = "fast";
    size = "2GiB";
  };
  nesting = false;
  cpu = "1";
  memory = "512MiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
