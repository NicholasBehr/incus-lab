# Shared by every host and guest built through the flake's mkSystem helper.
{ config, lib, ... }:
lib.mkIf config.nix.enable {
  nix = {
    gc = {
      automatic = lib.mkDefault true;
      dates = lib.mkDefault "daily";
      randomizedDelaySec = lib.mkDefault "1h";
      persistent = lib.mkDefault true;
      # Plain collection preserves profile generations and explicit GC roots.
      # Generation pruning must be a separate recovery-aware operator decision.
      options = lib.mkDefault "";
    };
    settings = {
      min-free = lib.mkDefault (1024 * 1024 * 1024);
      max-free = lib.mkDefault (4 * 1024 * 1024 * 1024);
      keep-outputs = lib.mkDefault false;
      keep-derivations = lib.mkDefault true;
    };
  };
  systemd.services.nix-gc.serviceConfig = {
    Nice = lib.mkDefault 19;
    IOSchedulingClass = lib.mkDefault "idle";
  };
}
