{
  lib ? (builtins.getFlake "path:${toString ../..}").inputs.nixpkgs.lib,
}:
let
  inherit (import ./fixtures.nix) services declaration;
  compile = import ../../lib/deployment-inventory.nix { inherit lib services; };
in
compile declaration
