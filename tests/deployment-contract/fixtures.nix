let
  disks = prefix: map (n: "/dev/disk/by-id/${prefix}-synthetic-${toString n}");
  incus = hostname: virtual: {
    inherit hostname;
    system = "incus";
    install.zfs = {
      nvmeIds = disks (if virtual then "scsi" else "nvme") [
        1
        2
        3
        4
      ];
      hddIds = disks (if virtual then "scsi" else "ata") [
        5
        6
        7
      ];
      espSize = if virtual then "256M" else "2G";
    };
    budget = {
      cpu = 4;
      memoryMiB = 8192;
      diskMiB = {
        fast = 131072;
        bulk = 524288;
      };
    };
  };
  paperless = host: name: {
    inherit host name;
    service = "paperless";
    cpu = 2;
    memoryMiB = 4096;
    rootMiB = 16384;
    volumes = {
      persist.sizeMiB = 16384;
      data = {
        pool = "bulk";
        sizeMiB = 102400;
      };
    };
    backup = {
      windows = [ "night" ];
      retention.daily = 7;
    };
    upgrade = "minor";
  };
in
{
  # Synthetic requirements for exercising the schema, not release metadata.
  services = {
    paperless = {
      memoryMiB = 2048;
      rootMiB = 8192;
      persistMiB = 4096;
      dataMiB = 1024;
    };
    kafka = {
      memoryMiB = 2048;
      rootMiB = 8192;
      persistMiB = 4096;
      dataMiB = null;
    };
  };
  declaration = {
    schema = 1;
    project = "test";
    hosts = {
      physical = incus "lab-metal" false;
      vm = incus "lab-virtual" true;
      exit = {
        system = "gateway";
        hostname = "lab-exit";
        install.gatewayDisk = "/dev/vda";
      };
    };
    guests = {
      documents = paperless "physical" "docs-home";
      archive = (paperless "vm" "docs-office") // {
        cpu = 1;
        upgrade = "patch";
      };
      events = {
        name = "events-lab";
        host = "vm";
        service = "kafka";
        cpu = 1;
        memoryMiB = 2048;
        rootMiB = 8192;
        volumes = { };
        backup = {
          windows = [ ];
          retention.last = 2;
        };
      };
    };
  };
}
