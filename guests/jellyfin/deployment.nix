{
  schema = 2;
  backup = {
    mode = "scheduled";
    windows = [ "night" ];
    retention.daily = 7;
  };
  instance_type = "container";
  profile = "default";
  root_size = "32GiB";
  volumes.persist = {
    pool = "fast";
    size = "16GiB";
  };
  nesting = false;
  intel_render = true;
  cpu = "2";
  memory = "2GiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
