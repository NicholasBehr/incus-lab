# Synthetic peer directory for the disposable nested backup lab only.
{ lib, pkgs, ... }:
let
  provider = pkgs.writeShellScriptBin "tailscale" ''
    [[ "$*" == "status --json" ]] || exit 1
    extra=""
    if [[ -e /run/extra-broker ]]; then extra=',"extra":{"Tags":["tag:kafka"]}'; fi
    printf '{"BackendState":"Running","Self":{"Online":true,"Tags":["tag:t3","tag:kafka-reader"]},"Peer":{"fixture":{"Online":true,"Tags":["tag:kafka"],"DNSName":"kafka.example.ts.net.","TailscaleIPs":["10.78.0.2"]}%s}}\n' "$extra"
  '';
in
{
  services.tailscale.package = lib.mkForce provider;
  systemd.services.tailscaled.serviceConfig = {
    Type = lib.mkForce "simple";
    ExecStart = lib.mkForce "${pkgs.coreutils}/bin/sleep infinity";
  };
}
