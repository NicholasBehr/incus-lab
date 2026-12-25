# Isolated nested lab bridge only. No Tailscale credentials or production access.
{ pkgs, ... }:
{
  imports = [ (import ../../../guests/kafka/service.nix { synthetic = true; }) ];
  # Only the isolated stress and acceptance clients use Python.
  environment.systemPackages = [ (pkgs.python3.withPackages (ps: [ ps.confluent-kafka ])) ];
  systemd.services.fixture-kafka = {
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExists = "/persist/kafka/hostname";
    after = [ "kafka-topics.service" ];
    serviceConfig = {
      ExecStart = "${pkgs.socat}/bin/socat OPENSSL-LISTEN:9092,fork,reuseaddr,cert=/persist/kafka/ca.pem,key=/persist/kafka/server.key,verify=0 TCP4:127.0.0.1:19093";
      Restart = "on-failure";
    };
  };
}
