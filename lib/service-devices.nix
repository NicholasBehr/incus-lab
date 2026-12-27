# Build the persistent Incus disk devices for one service. Volume creation and
# actual attachment verification are separate lifecycle operations.
{ lib }:
{
  name,
  type,
  secondaryPool ? null,
  scratch ? false,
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
  builtins.isBool scratch && (!scratch || type == "container")
) "scratch requires a container";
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
  persist = mkDisk "fast" "persist" "/persist";
}
// lib.optionalAttrs (secondaryPool != null) {
  persist-data = mkDisk secondaryPool "persist-data" "/persist-data";
}
// lib.optionalAttrs scratch {
  scratch = mkDisk "fast" "scratch" "/scratch";
}
