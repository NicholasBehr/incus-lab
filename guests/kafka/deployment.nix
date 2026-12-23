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
    size = "32GiB";
  };
  nesting = false;
  cpu = "1";
  memory = "2GiB";
  health = [ [ "/run/current-system/sw/bin/kafka-deployment-health" ] ];
}
