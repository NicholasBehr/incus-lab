# Synthetic host fixtures also consume the lab policy without the full host.
{ config, lib, ... }:
import ../../modules/nixos/incus-host/projects.nix { inherit config lib; } (import ./site.nix)
