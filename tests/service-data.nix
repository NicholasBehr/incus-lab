{ guest }:
let
  c = guest.config;
  guarded = c.services.incusGuestPersistence.guardedServices;
in
assert builtins.any (
  mount:
  mount.where == "/data"
  && mount.what == "/persist-data"
  && mount.options == "bind"
  && mount.unitConfig.ConditionPathIsMountPoint == "/persist-data"
) c.systemd.mounts;
assert guarded != [ ];
assert builtins.all (
  name:
  let
    unit = c.systemd.services.${name};
  in
  builtins.elem "data.mount" unit.requires && builtins.elem "data.mount" unit.after
) guarded;
true
