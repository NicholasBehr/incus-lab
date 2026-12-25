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
      // {
        "github.releases.v1" = {
          "cleanup.policy" = "delete";
          "retention.ms" = "604800000";
          "retention.bytes" = "67108864";
          "segment.bytes" = "8388608";
          "segment.ms" = "3600000";
          "max.message.bytes" = "16384";
        };
      }
    )
  );
  manage = "${python}/bin/python3 ${./topics.py} ${topics}";
  health = pkgs.writeShellScriptBin "kafka-health" ''
    set -eu
    ${pkgs.systemd}/bin/systemctl is-active --quiet kafka-topics.service
    exec ${manage} check
  '';
  enroll = pkgs.writeShellScriptBin "kafka-enroll" ''
    set -eu
    export PATH=/run/current-system/sw/bin
    guest-state status >/dev/null
    exec ${pkgs.util-linux}/bin/flock -w 60 /run/kafka-enrollment/lock ${python}/bin/python3 ${./topics.py} ${topics} enroll "$@"
  '';
  bootstrap = pkgs.writeShellScriptBin "kafka-deployment-health" ''
    exec /run/current-system/sw/bin/guest-health
  '';
  properties = pkgs.writeText "kraft.properties" ''
    process.roles=broker,controller
    node.id=1
    controller.quorum.voters=1@127.0.0.1:9093
    listeners=INTERNAL://127.0.0.1:19092,CONTROLLER://127.0.0.1:9093,EVENTS://127.0.0.1:19093
    controller.listener.names=CONTROLLER
    inter.broker.listener.name=INTERNAL
    listener.security.protocol.map=CONTROLLER:PLAINTEXT,INTERNAL:PLAINTEXT,EVENTS:SASL_PLAINTEXT
    listener.name.events.sasl.enabled.mechanisms=SCRAM-SHA-512
    listener.name.events.scram-sha-512.sasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required;
    connections.max.reauth.ms=300000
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
    enroll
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
    ]
    ++ lib.optional (!synthetic) "kafka-enrollment";
  };
  services.guestHealth.checks.broker = [ "/run/current-system/sw/bin/kafka-health" ];
  services.serviceTailscale = lib.mkIf (!synthetic) {
    enable = true;
    tag = "tag:kafka";
    stateDirectory = "/persist/tailscale";
    tlsTerminatedPort = 9092;
    tlsTerminatedUpstream = "tcp://127.0.0.1:19093";
    upstreamServices = [ "kafka-topics.service" ];
  };
  services.serviceEnrollment = lib.mkIf (!synthetic) {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
    providers.broker = {
      required = true;
      binary = pkgs.writeShellScript "enroll-broker" ''
        exec ${enroll}/bin/kafka-enroll "$1"
      '';
    };
  };
  users.users.broker = {
    isSystemUser = true;
    group = "broker";
    uid = 27801;
  };
  users.groups.broker.gid = 27801;
  systemd.services.service-tailscale-serve = lib.mkIf (!synthetic) {
    unitConfig.ConditionPathExists = "/persist/kafka/hostname";
  };
  networking.firewall.interfaces.tailscale0.allowedTCPPorts = lib.optional (!synthetic) 9094;
  systemd.tmpfiles.rules = [ "d /run/kafka-enrollment 0700 root root -" ];

  systemd.services.kafka-enrollment = lib.mkIf (!synthetic) {
    wantedBy = [ "multi-user.target" ];
    after = [
      "kafka-topics.service"
      "tailscaled.service"
    ];
    unitConfig.ConditionPathExists = "/sys/class/net/eth0";
    environment.ENROLLMENT_INTERFACE = "tailscale0";
    serviceConfig = {
      ExecStart = "${pkgs.python3}/bin/python3 -I ${./enrollment.py} ${"$"}{ENROLLMENT_INTERFACE}";
      Environment = "PATH=/run/current-system/sw/bin";
      Restart = "always";
      RestartSec = 30;
      NoNewPrivileges = true;
      ProtectSystem = "strict";
      ReadWritePaths = [
        "/run/kafka-enrollment"
        "/persist/kafka-access"
      ];
      PrivateTmp = true;
      InaccessiblePaths = [ "-/persist/tailscale" ];
    };
  };
  systemd.services.kafka = {
    wantedBy = [ "multi-user.target" ];
    wants = [ "kafka-topics.service" ];
    path = [
      pkgs.util-linux
      pkgs.coreutils
      pkgs.gnugrep
      pkgs.findutils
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
      ExecStartPre = lib.mkAfter [
        "+${pkgs.writeShellScript "prepare-kafka" ''
          set -eu
          test "$(findmnt -n -M /persist -o FSTYPE)" = zfs
          cd /persist
          for name in kafka-access kafka-access/policies.json kafka kafka/kraft kafka/logs kafka/hostname .kafka-initialized; do
            test ! -L "$name"
          done
          install -d -m 0755 -o root -g root kafka-access
          # A new guest, including a Tailscale-only 1.1 installation, has
          # no Kafka directory. Never format over an incomplete existing pair.
          if [[ ! -e kafka && ! -e .kafka-initialized ]]; then
            install -d -m 0755 -o root -g root kafka
            install -d -m 0700 -o broker -g broker kafka/kraft kafka/logs
            touch .kafka-initialized
            touch /run/kafka/initialize
          else
            test -s kafka/kraft/meta.properties
            test -s kafka/logs/meta.properties
            touch .kafka-initialized
          fi
        ''}"
      ];
    };
    script = ''
      set -eu
      cd /run/kafka
      # Until enrollment only the guest can connect. Keep broker startup
      # independent of Tailscale and DNS during an isolated root upgrade.
      endpoint=127.0.0.1:19093
      if test -e /persist/kafka/hostname; then
        host=$(cat /persist/kafka/hostname)
        [[ $host =~ ^[a-zA-Z0-9][a-zA-Z0-9.-]{0,252}$ ]]
        endpoint="$host:9092"
      fi
      cat ${properties} >server.properties
      echo "advertised.listeners=INTERNAL://127.0.0.1:19092,EVENTS://$endpoint" >>server.properties
      a=/persist/kafka/kraft
      b=/persist/kafka/logs
      if test -e initialize; then
        id=$(${server}/bin/kafka-storage.sh random-uuid)
        ${server}/bin/kafka-storage.sh format --cluster-id "$id" --config /run/kafka/server.properties
      fi
      id=$(grep '^cluster.id=.' "$a/meta.properties")
      test "$id" = "$(grep '^cluster.id=.' "$b/meta.properties")"
      exec ${server}/bin/kafka-server-start.sh /run/kafka/server.properties
    '';
  };
  systemd.services.kafka-topics = {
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
