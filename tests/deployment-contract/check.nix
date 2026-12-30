{
  lib ? (builtins.getFlake "path:${toString ../..}").inputs.nixpkgs.lib,
}:
let
  inherit (import ./fixtures.nix) services declaration;
  compile = import ../../lib/deployment-inventory.nix { inherit lib services; };
  render = patch: compile (lib.recursiveUpdate declaration patch);
  baseline = render { };
  additional = declaration.guests.documents // {
    name = "docs-personal";
  };
  expanded = render { guests.personal = additional; };
  moved = render { guests.events.host = "physical"; };
  resized = render { guests.archive.memoryMiB = 5120; };
  diskChange = render { hosts.vm.install.zfs.espSize = "512M"; };
  exact = render {
    hosts.vm.budget = {
      cpu = 2;
      memoryMiB = 6144;
      diskMiB = {
        fast = 45056;
        bulk = 102400;
      };
    };
  };
  other = import ../../lib/deployment-inventory.nix {
    inherit lib;
    services = lib.recursiveUpdate services { paperless.allowUnprotectedData = true; };
  } (lib.recursiveUpdate declaration { guests.archive.volumes.data.backup = false; });
  invalid = {
    schema.schema = 2;
    administrative.project = "default";
    unknownProject.project = "preview";
    unknownService.guests.events.service = "missing";
    multipleOwners.guests.documents.host = [
      "physical"
      "vm"
    ];
    duplicateName.guests.personal = declaration.guests.documents;
    duplicateHostName.guests.events.name = "lab-metal";
    overcommitted.guests.personal = additional // {
      memoryMiB = 4097;
    };
    missingRoot.guests.archive.rootMiB = 0;
    negativeData.guests.documents.volumes.data.sizeMiB = -1;
    emptyConnectionBudget.hosts.vm.backupConnections = 0;
    unknownHost.guests.archive.host = "absent";
    wrongHost.guests.documents.host = "exit";
    malformedId.hosts."bad/id" = declaration.hosts.exit // {
      hostname = "another";
    };
    idCollision.guests.exit = declaration.guests.documents // {
      name = "more";
    };
    nameCollision.guests.events.name = "docs-office";
    gatewayBudget.hosts.exit.budget = declaration.hosts.vm.budget;
    mixedLayout.hosts.vm.install.gatewayDisk = "/dev/sda";
    duplicateDisk.hosts.vm.install.zfs.hddIds = [
      (builtins.head declaration.hosts.vm.install.zfs.nvmeIds)
      "/dev/disk/by-id/disk-x"
      "/dev/disk/by-id/disk-y"
    ];
    secrets.guests.events.passphrase = "synthetic";
    channels.guests.events.channel = "stable";
    version.guests.archive.version = "1.0.0";
    vmGuest.guests.events.instanceType = "virtual-machine";
    major.guests.events.upgrade = "major";
    schedule.guests.events.upgrade = "minor";
    duplicateWindow.guests.archive.backup.windows = [
      "night"
      "night"
    ];
    retention.guests.events.backup.retention.weeks = 1;
    zero.guests.events.backup.retention.last = 0;
    persistOptOut.guests.archive.volumes.persist.backup = false;
    dataOptOut.guests.archive.volumes.data.backup = false;
    requiredData.guests.archive.volumes.data = null;
    extraData.guests.events.volumes.data.sizeMiB = 4096;
    minimum.guests.events.memoryMiB = 1024;
    missingPool.guests.archive.volumes.persist.pool = "missing";
    memory.hosts.vm.budget.memoryMiB = 6143;
    cpu.hosts.vm.budget.cpu = 1;
    fast.hosts.vm.budget.diskMiB.fast = 45055;
    bulk.hosts.vm.budget.diskMiB.bulk = 102399;
  };
  accepted = lib.filterAttrs (
    _: patch: (builtins.tryEval (builtins.deepSeq (render patch) true)).success
  ) invalid;
in
assert lib.assertMsg (
  accepted == { }
) "Unexpectedly accepted: ${lib.concatStringsSep ", " (builtins.attrNames accepted)}";
assert
  baseline.vm.runtime.guests.events.volumes.persist == {
    pool = "fast";
    sizeMiB = 4096;
  };
assert baseline.vm.runtime.guests.events.upgrade == "manual";
assert baseline.exit.runtime.guests == { };
assert
  builtins.attrNames baseline.vm.runtime.guests == [
    "archive"
    "events"
  ];
assert
  baseline.physical.runtime.guests.documents.service == baseline.vm.runtime.guests.archive.service;
assert
  baseline.vm.provisioning.guests.archive.protected == [
    "persist"
    "data"
  ];
assert other.vm.provisioning.guests.archive.protected == [ "persist" ];
# Adding another instance of an existing service only changes its owner's
# guest maps. Resizing an instance leaves its provisioning scope intact.
assert
  expanded == lib.recursiveUpdate baseline {
    physical = {
      runtime.guests.personal = baseline.physical.runtime.guests.documents // {
        inherit (additional) name;
      };
      provisioning.guests.personal = baseline.physical.provisioning.guests.documents;
    };
  };
# A reassignment projects exactly one new owner and removes the previous
# assignment in both views. This projection alone cannot authorize a move.
assert
  moved == baseline
  // {
    vm = baseline.vm // {
      runtime = baseline.vm.runtime // {
        guests = removeAttrs baseline.vm.runtime.guests [ "events" ];
      };
      provisioning = baseline.vm.provisioning // {
        guests = removeAttrs baseline.vm.provisioning.guests [ "events" ];
      };
    };
    physical = lib.recursiveUpdate baseline.physical {
      runtime.guests.events = baseline.vm.runtime.guests.events // {
        host = "physical";
      };
      provisioning.guests.events = baseline.vm.provisioning.guests.events;
    };
  };
assert resized.vm.runtime != baseline.vm.runtime && resized.vm.install == baseline.vm.install;
assert resized.vm.provisioning == baseline.vm.provisioning && resized.physical == baseline.physical;
assert diskChange.vm.install != baseline.vm.install && diskChange.vm.runtime == baseline.vm.runtime;
assert exact.vm.runtime.guests == baseline.vm.runtime.guests;
{
  rejected = builtins.length (builtins.attrNames invalid);
  projections = "passed";
}
