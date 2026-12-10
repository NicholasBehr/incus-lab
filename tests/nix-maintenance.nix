{ lib, systems }:
assert builtins.all (
  system:
  let
    c = system.config;
  in
  c.nix.gc.automatic
  && c.nix.gc.dates == [ "daily" ]
  && c.nix.gc.options == ""
  && c.nix.gc.randomizedDelaySec == "1h"
  && c.nix.gc.persistent
  && c.nix.settings.min-free > 0
  && c.nix.settings.max-free > c.nix.settings.min-free
  && !c.nix.settings.keep-outputs
  && c.nix.settings.keep-derivations
  && c.systemd.timers.nix-gc.timerConfig.Persistent
  && c.systemd.timers.nix-gc.timerConfig.RandomizedDelaySec == "1h"
  && lib.hasSuffix "/bin/nix-collect-garbage " c.systemd.services.nix-gc.script
  && c.systemd.services.nix-gc.serviceConfig.Nice == 19
) systems;
true
