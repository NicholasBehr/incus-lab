{
  schema = 1;
  instance_type = "container";
  profile = "default";
  root_size = "16GiB";
  volumes = {
    persist = {
      pool = "fast";
      size = "32GiB";
    };
    persist-data = {
      pool = "fast";
      size = "1TB";
    };
  };
  nesting = false;
  cpu = "2";
  memory = "4GiB";
  health = [ [ "/run/current-system/sw/bin/nextcloud-health" ] ];
}
