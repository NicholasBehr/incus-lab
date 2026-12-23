{ guest, kind }:
let
  c = guest.config;
  deployment = import (../guests + "/${kind}/deployment.nix");
  checks = builtins.fromJSON (
    builtins.unsafeDiscardStringContext c.environment.etc."guest-health.json".text
  );
  unitCheck =
    name:
    checks.${name}.required
    &&
      builtins.tail checks.${name}.argv == [
        "is-active"
        "--quiet"
        name
      ];
in
assert deployment.health == [ [ "/run/current-system/sw/bin/guest-health" ] ];
assert checks.persistence.required && checks.application.required;
assert c.services.guestHealth.units != [ ] && builtins.all unitCheck c.services.guestHealth.units;
assert (kind != "immich") || !checks.machine-learning.required;
true
