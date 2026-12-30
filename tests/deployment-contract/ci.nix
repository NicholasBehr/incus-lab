{ pkgs }:
let
  inherit (pkgs) lib;
  # Force assertions while evaluating the check graph, even on a cache hit.
  assertions = import ./check.nix { inherit lib; };
  plans = import ./. { inherit lib; };
in
pkgs.writeText "deployment-inventory.json" (builtins.toJSON { inherit assertions plans; })
