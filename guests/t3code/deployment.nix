# Data only: service-deploy reads this file from the image's exact Git revision.
{
  schema = 1;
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
  health = [
    [
      "/run/current-system/sw/bin/service-enroll"
      "prepare"
    ]
    [
      "/run/current-system/sw/bin/systemctl"
      "is-active"
      "t3code"
    ]
    [
      "/run/current-system/sw/bin/curl"
      "--max-time"
      "10"
      "--fail"
      "--silent"
      "--output"
      "/dev/null"
      "http://127.0.0.1:3773/"
    ]
  ];
}
