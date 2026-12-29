# Build the persistent Incus disk devices for one service. Volume creation and
# actual attachment verification are separate lifecycle operations.
{ lib }:
{
  name,
  type,
  primaryPool ? "fast",
  secondaryPool ? null,
  project ? "prod",
  dependent ? false,
}:
assert lib.assertMsg (
  builtins.match "[a-z][a-z0-9-]*" name != null
) "service name must contain only lowercase letters, digits and hyphens";
assert lib.assertMsg (builtins.elem type [
  "container"
  "virtual-machine"
]) "service type must be container or virtual-machine";
assert lib.assertMsg (builtins.elem primaryPool [
  "fast"
  "bulk"
]) "primary service volume must use fast or bulk";
assert lib.assertMsg (builtins.elem secondaryPool [
  null
  "fast"
  "bulk"
]) "secondary service volume must use fast or bulk";
assert lib.assertMsg (builtins.elem project [
  "prod"
  "test"
]) "service project must be prod or test";
assert lib.assertMsg (builtins.isBool dependent) "dependent must be a boolean";
assert lib.assertMsg (
  !dependent || project == "test"
) "dependent persistence is only allowed in test";
let
  mkDisk =
    pool: suffix: path:
    {
      type = "disk";
      inherit pool path;
      source = "${name}-${suffix}";
    }
    // lib.optionalAttrs (type == "virtual-machine") {
      "io.bus" = "virtiofs";
    }
    // lib.optionalAttrs dependent {
      dependent = "true";
    };
in
{
  persist = mkDisk primaryPool "persist" "/persist";
}
// lib.optionalAttrs (secondaryPool != null) {
  data = mkDisk secondaryPool "data" "/data";
}
