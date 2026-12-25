{ guest }:
let
  c = guest.config;
  deployment = import ../guests/kafka/deployment.nix;
in
assert c.boot.isContainer;
assert deployment.cpu == "1" && deployment.memory == "2GiB";
assert
  builtins.match ".*ActiveProcessorCount=1 .*" c.systemd.services.kafka.environment.KAFKA_JVM_PERFORMANCE_OPTS
  != null;
assert !deployment.nesting;
assert builtins.attrNames deployment.volumes == [ "persist" ];
assert deployment.volumes.persist.pool == "fast";
assert c.services.incusGuestPersistence.identityFromIncus;
assert !c.services.incusGuestPersistence.secondary;
assert builtins.all
  (name: builtins.elem "incus-guest-persistence.service" c.systemd.services.${name}.requires)
  [
    "kafka"
    "kafka-topics"
  ];
assert deployment.health == [ [ "/run/current-system/sw/bin/kafka-deployment-health" ] ];
assert c.services.guestHealth.checks ? broker;
assert c.services.serviceTailscale.stateDirectory == "/persist/tailscale";
assert c.services.serviceTailscale.tag == "tag:kafka";
assert c.services.serviceTailscale.tcpForwards == { };
assert c.services.serviceTailscale.tlsTerminatedUpstream == "tcp://127.0.0.1:19093";
assert c.services.serviceTailscale.tlsTerminatedPort == 9092;
assert c.networking.firewall.allowedTCPPorts == [ ];
assert
  builtins.sort builtins.lessThan c.networking.firewall.interfaces.tailscale0.allowedTCPPorts == [
    9092
    9094
  ];
assert !c.services.openssh.enable;
true
