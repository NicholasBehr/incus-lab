{
  schema = 2;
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
    size = "4GiB";
  };
  volumes.data = {
    pool = "bulk";
    source = "library";
    backup = false;
  };
  nesting = false;
  cpu = "1";
  memory = "1GiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
