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
  # Production uses the exclusive radio bridge. The test profile of this name
  # uses incusbr0, so the same artifact has no access to the real coordinator.
  profile = "home-assistant";
  root_size = "16GiB";
  volumes = {
    persist = {
      pool = "fast";
      size = "16GiB";
    };
  };
  nesting = false;
  cpu = "2";
  memory = "2GiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
