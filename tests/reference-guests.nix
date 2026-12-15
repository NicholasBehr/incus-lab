{
  lib,
  container,
  vm,
}:
let
  check =
    guest: type: name:
    let
      inherit (guest) config;
      guard = config.services.incusGuestPersistence;
      http = config.systemd.services.reference-http;
      tailscaled = config.systemd.services.tailscaled;
    in
    guard.project == "test"
    && guard.instanceType == type
    && guard.name == name
    && builtins.elem "incus-guest-persistence.service" http.requires
    && builtins.elem "incus-guest-persistence.service" tailscaled.requires
    && config.services.serviceTailscale.enable
    && config.services.serviceTailscale.serve."/" == "http://127.0.0.1:8080"
    && builtins.elem "--state=/persist/tailscale/tailscaled.state" config.services.tailscale.extraDaemonFlags
    && lib.hasInfix "--bind 127.0.0.1" http.serviceConfig.ExecStart;
in
assert check container "container" "reference-container";
assert check vm "virtual-machine" "reference-vm";
true
