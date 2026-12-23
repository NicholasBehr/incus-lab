# Data only: deploy-guest reads this file from the image's exact Git revision.
{
  schema = 2;
  upgrade = {
    mode = "automatic";
    allow = "minor";
  };
  backup = {
    mode = "scheduled";
    windows = [
      "night"
      "afternoon"
    ];
    retention.daily = 7;
  };
  instance_type = "container";
  profile = "default";
  root_size = "64GiB";
  volumes.persist = {
    pool = "fast";
    size = "32GiB";
  };
  nesting = true;
  cpu = "2";
  memory = "4GiB";
  health = [ [ "/run/current-system/sw/bin/guest-health" ] ];
}
