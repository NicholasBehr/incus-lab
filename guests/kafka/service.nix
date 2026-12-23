{
  synthetic ? false,
}:
{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  server = pkgs.apacheKafka;
  python = pkgs.python3.withPackages (ps: [ ps.confluent-kafka ]);
  topics = pkgs.writeText "topics.json" (
    builtins.toJSON (
      lib.genAttrs
        (map (name: "incus.${name}.v1") [
          "health"
          "resources"
          "storage"
          "backup"
          "deployment"
          "operations"
          "inventory"
        ])
        (
          name:
          let
            metrics = name == "incus.resources.v1";
          in
          {
            "cleanup.policy" = if metrics then "delete" else "compact";
            "retention.ms" = if metrics then "604800000" else "-1";
            "retention.bytes" = if metrics then "2147483648" else "-1";
            "segment.bytes" = "16777216";
            "segment.ms" = "3600000";
            "max.compaction.lag.ms" = "86400000";
          }
        )
    )
  );
  manage = "${python}/bin/python3 ${./topics.py} ${topics}";
  health = pkgs.writeShellScriptBin "kafka-health" ''
    set -eu
    ${pkgs.systemd}/bin/systemctl is-active --quiet kafka-topics.service
    exec ${manage} check
  '';
  # Create and setup check the contract before interactive network enrollment.
  # Keep the independently sampled guest-health report strict throughout.
  bootstrap = pkgs.writeShellScriptBin "kafka-deployment-health" ''
    set -eu
    bin=/run/current-system/sw/bin
    "$bin/guest-state" status
    if [[ ! -e /persist/kafka && ! -L /persist/kafka ]]; then
      state=$("$bin/enroll-service" status tailscale 2>/dev/null || true)
      if [[ "$state" == "tailscale: not enrolled" ]]; then
        echo "Initial setup only. Broker unavailable until Tailscale and Kafka TLS provisioning." >&2
        exit 0
      fi
    fi
    exec "$bin/guest-health"
  '';
  properties = pkgs.writeText "kraft.properties" ''
    process.roles=broker,controller
    node.id=1
    controller.quorum.voters=1@127.0.0.1:9093
    listeners=INTERNAL://127.0.0.1:19092,CONTROLLER://127.0.0.1:9093,EVENTS://${
      if synthetic then "0.0.0.0" else "127.0.0.1"
    }:9092
    controller.listener.names=CONTROLLER
    inter.broker.listener.name=INTERNAL
    listener.security.protocol.map=CONTROLLER:PLAINTEXT,INTERNAL:PLAINTEXT,EVENTS:SSL
    listener.name.events.ssl.client.auth=required
    listener.name.events.ssl.keystore.type=PEM
    listener.name.events.ssl.keystore.location=/run/kafka/server.pem
    listener.name.events.ssl.truststore.type=PEM
    listener.name.events.ssl.truststore.location=/run/kafka/ca.pem
    authorizer.class.name=org.apache.kafka.metadata.authorizer.StandardAuthorizer
    super.users=User:ANONYMOUS
    allow.everyone.if.no.acl.found=false
    metadata.log.dir=/persist/kafka/kraft
    log.dirs=/persist/kafka/logs
    default.replication.factor=1
    offsets.topic.replication.factor=1
    transaction.state.log.replication.factor=1
    transaction.state.log.min.isr=1
    auto.create.topics.enable=false
    log.flush.interval.messages=1
    log.cleaner.dedupe.buffer.size=33554432
  '';
in
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/guest-health.nix
    ../../modules/nixos/service-tailscale.nix
  ];
  boot.isContainer = true;
  system.installer.channel.enable = false;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "kafka-container-image";
    }
  );
  networking.hostName = if synthetic then "kafka-test" else "";
  networking.firewall.enable = true;
  networking.firewall.allowedTCPPorts = lib.optional synthetic 9092;
  services.openssh.enable = false;
  environment.systemPackages = [
    server
    python
    health
  ]
  ++ lib.optional (!synthetic) bootstrap;
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = !synthetic;
    project = if synthetic then "test" else null;
    name = if synthetic then "kafka-test" else null;
    instanceType = "container";
    guardedServices = [
      "kafka"
      "kafka-topics"
    ];
  };
  services.guestHealth.checks.broker = [ "/run/current-system/sw/bin/kafka-health" ];
  services.serviceTailscale = lib.mkIf (!synthetic) {
    enable = true;
    tag = "tag:kafka";
    stateDirectory = "/persist/tailscale";
    tcpForwards."9092" = "tcp://127.0.0.1:9092";
    upstreamServices = [ "kafka-topics.service" ];
  };
  services.serviceEnrollment = lib.mkIf (!synthetic) {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
  };
  users.users.broker = {
    isSystemUser = true;
    group = "broker";
    uid = 27801;
  };
  users.groups.broker.gid = 27801;
  systemd.services.service-tailscale-serve = lib.mkIf (!synthetic) {
    unitConfig.ConditionPathExists = "/persist/kafka/tls/server.key";
  };
  systemd.services.kafka = {
    unitConfig.ConditionPathExists = "/persist/kafka";
    wantedBy = [ "multi-user.target" ];
    wants = [ "kafka-topics.service" ];
    path = [
      pkgs.util-linux
      pkgs.coreutils
      pkgs.gnugrep
      pkgs.findutils
      pkgs.openssl
    ];
    environment = {
      KAFKA_HEAP_OPTS = "-Xms256m -Xmx768m";
      LOG_DIR = "/run/kafka";
      KAFKA_JVM_PERFORMANCE_OPTS = "-XX:ActiveProcessorCount=${(import ./deployment.nix).cpu} -XX:+UseG1GC";
    };
    serviceConfig = {
      User = "broker";
      RuntimeDirectory = "kafka";
      RuntimeDirectoryMode = "0700";
      UMask = "0077";
      LimitNOFILE = 65536;
      Restart = "on-failure";
      RestartSec = 30;
      ExecStopPost = "+${pkgs.coreutils}/bin/rm -rf -- /run/kafka-tls";
      ExecStartPre = lib.mkAfter [
        "+${pkgs.writeShellScript "prepare-kafka" ''
          set -eu
          test "$(findmnt -n -M /persist -o FSTYPE)" = zfs
          install -d -m 0755 -o root -g root /persist/kafka
          install -d -m 0700 -o broker -g broker /persist/kafka/kraft /persist/kafka/logs
          # Incus can suppress systemd LoadCredential in unprivileged containers.
          # Use a fresh root-owned path outside the writable broker directory.
          rm -rf -- /run/kafka-tls
          install -d -m 0750 -o root -g broker /run/kafka-tls
          cd /persist/kafka/tls
          test "$(pwd -P)" = /persist/kafka/tls
          for file in server.key server.pem ca.pem hostname; do
            test -f "$file" && test ! -L "$file" || exit 1
            install -m 0640 -o root -g broker "$file" /run/kafka-tls/
          done
        ''}"
      ];
    };
    script = ''
      set -eu
      cd /run/kafka-tls
      host=$(cat hostname)
      [[ $host =~ ^[a-zA-Z0-9][a-zA-Z0-9.-]{0,252}$ ]]
      openssl verify -CAfile ca.pem -purpose sslserver ${
        if synthetic then "-verify_ip" else "-verify_hostname"
      } "$host" server.pem
      cat server.key server.pem >/run/kafka/server.pem
      cp ca.pem /run/kafka/ca.pem
      cd /run/kafka
      cat ${properties} >server.properties
      echo "advertised.listeners=INTERNAL://127.0.0.1:19092,EVENTS://$host:9092" >>server.properties
      a=/persist/kafka/kraft
      b=/persist/kafka/logs
      if [ -z "$(find "$a" "$b" -mindepth 1 -print -quit)" ]; then
        id=$(${server}/bin/kafka-storage.sh random-uuid)
        ${server}/bin/kafka-storage.sh format --cluster-id "$id" --config /run/kafka/server.properties
      fi
      id=$(grep '^cluster.id=.' "$a/meta.properties")
      test "$id" = "$(grep '^cluster.id=.' "$b/meta.properties")"
      exec ${server}/bin/kafka-server-start.sh /run/kafka/server.properties
    '';
  };
  systemd.services.kafka-topics = {
    unitConfig.ConditionPathExists = "/persist/kafka";
    requires = [ "kafka.service" ];
    after = [ "kafka.service" ];
    partOf = [ "kafka.service" ];
    serviceConfig = {
      Type = "oneshot";
      User = "broker";
      RemainAfterExit = true;
      TimeoutStartSec = 90;
      Restart = "on-failure";
      RestartSec = 5;
      ExecStart = "${manage} apply";
    };
  };
  system.stateVersion = "26.11";
}
