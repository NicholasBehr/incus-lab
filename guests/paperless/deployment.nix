# Data only: all persistent volumes use independent fast/ZFS filesystems.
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
  root_size = "16GiB";
  volumes = {
    persist = {
      pool = "fast";
      size = "16GiB";
    };
    persist-data = {
      pool = "fast";
      size = "100GiB";
    };
  };
  nesting = false;
  cpu = "2";
  memory = "4GiB";
  health = [
    [
      "/run/current-system/sw/bin/guest-state"
      "status"
    ]
    [
      "/run/current-system/sw/bin/systemctl"
      "is-active"
      "paperless-web"
      "paperless-task-queue"
      "paperless-consumer"
      "paperless-scheduler"
      "postgresql"
      "redis-paperless"
      "tika"
      "gotenberg"
    ]
    [
      "/run/current-system/sw/bin/curl"
      "--max-time"
      "10"
      "--fail"
      "--silent"
      "--output"
      "/dev/null"
      "http://127.0.0.1:8000/"
    ]
    [
      "/run/current-system/sw/bin/curl"
      "--max-time"
      "10"
      "--fail"
      "--silent"
      "--output"
      "/dev/null"
      "http://127.0.0.1:3000/health"
    ]
    [
      "/run/current-system/sw/bin/curl"
      "--max-time"
      "10"
      "--fail"
      "--silent"
      "--output"
      "/dev/null"
      "http://127.0.0.1:9998/version"
    ]
  ];
}
