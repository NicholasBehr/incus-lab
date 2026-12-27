{ lib }:
let
  mk = import ../lib/service-devices.nix { inherit lib; };
  container = mk {
    name = "app";
    type = "container";
  };
  vm = mk {
    name = "app";
    type = "virtual-machine";
    secondaryPool = "bulk";
  };
  samePool = mk {
    name = "app";
    type = "container";
    secondaryPool = "fast";
    scratch = true;
  };
  ephemeralTest = mk {
    name = "scratch";
    type = "container";
    project = "test";
    dependent = true;
    secondaryPool = "bulk";
  };
  rejects = args: !(builtins.tryEval (builtins.deepSeq (mk args) true)).success;
in
assert
  container.persist == {
    type = "disk";
    pool = "fast";
    path = "/persist";
    source = "app-persist";
  };
assert !(container ? persist-data);
assert !(container ? scratch);
assert
  samePool.scratch == {
    type = "disk";
    pool = "fast";
    source = "app-scratch";
    path = "/scratch";
  };
assert rejects {
  name = "app";
  type = "virtual-machine";
  scratch = true;
};
assert samePool.persist.pool == "fast";
assert samePool.persist-data.pool == "fast";
assert samePool.persist.source != samePool.persist-data.source;
assert vm.persist."io.bus" == "virtiofs";
assert ephemeralTest.persist.dependent == "true";
assert ephemeralTest.persist-data.dependent == "true";
assert
  vm.persist-data == {
    type = "disk";
    pool = "bulk";
    path = "/persist-data";
    source = "app-persist-data";
    "io.bus" = "virtiofs";
  };
assert rejects {
  name = "App";
  type = "container";
};
assert rejects {
  name = "app";
  type = "virtual-machine";
  secondaryPool = "external";
};
assert rejects {
  name = "app";
  type = "vm";
};
assert rejects {
  name = "app";
  type = "container";
  project = "prod";
  dependent = true;
};
true
