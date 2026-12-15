{
  schema = 1;
  instance_type = "container";
  profile = "default";
  root_size = "2GiB";
  volumes = {
    persist = {
      pool = "fast";
      size = "256MiB";
    };
    persist-data = {
      pool = "fast";
      size = "512MiB";
    };
  };
  nesting = false;
  cpu = "1";
  memory = "256MiB";
  health = [
    [
      "/run/current-system/sw/bin/service-enroll"
      "prepare"
    ]
    [
      "/run/current-system/sw/bin/systemctl"
      "is-active"
      "deployment-fixture"
    ]
  ];
}
