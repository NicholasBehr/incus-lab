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
    primaryPool = "bulk";
    secondaryPool = "bulk";
  };
  samePool = mk {
    name = "app";
    type = "container";
    secondaryPool = "fast";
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
assert !(container ? data);
assert samePool.persist.pool == "fast";
assert samePool.data.pool == "fast";
assert samePool.persist.source != samePool.data.source;
assert vm.persist.pool == "bulk";
assert rejects {
  name = "app";
  type = "container";
  primaryPool = "other";
};
assert vm.persist."io.bus" == "virtiofs";
assert ephemeralTest.persist.dependent == "true";
assert ephemeralTest.data.dependent == "true";
assert
  vm.data == {
    type = "disk";
    pool = "bulk";
    path = "/data";
    source = "app-data";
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
