# Synthetic Serve in a disposable nested backup-lab only. Terminate real TLS
# on its private test bridge, forwarding authenticated traffic to loopback.
{ lib, pkgs, ... }:
let
  ctl = "${pkgs.systemd}/bin/systemctl";
  provider = pkgs.writeShellScriptBin "tailscale" ''
    set -eu
    state=/persist/tailscale/tailscaled.state
    case "$*" in
      "up "*)
        [[ " $* " == *" --hostname=kafka "* && " $* " == *" --advertise-tags=tag:kafka "* ]]
        umask 077
        if ! test -s /persist/kafka/fixture.pem; then
          ${pkgs.openssl}/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 2 \
            -subj /CN=kafka.example.ts.net -addext subjectAltName=DNS:kafka.example.ts.net \
            -keyout /persist/kafka/fixture.key -out /persist/kafka/fixture.pem 2>/dev/null
        fi
        printf synthetic >"$state"
        ;;
      "status --json"|"status --json --peers=false")
        if test -f /run/fixture-identity; then
          ${pkgs.coreutils}/bin/cat /run/fixture-identity
        elif test -s "$state"; then
          echo '{"BackendState":"Running","HaveNodeKey":true,"Self":{"Online":true,"DNSName":"kafka.example.ts.net.","Tags":["tag:kafka"]}}'
        else
          echo '{"BackendState":"NeedsLogin","HaveNodeKey":false}'
        fi
        ;;
      "whois --json "*)
        ip="''${3%:*}"
        if test -e /run/policy-admin; then
          printf '{"Node":{"StableID":"admin","Addresses":["%s/32"]},"UserProfile":{"LoginName":"fixture"},"CapMap":{"incus-lab.net/kafka-policy":[{"edit":true}]}}\n' "$ip"
          exit
        fi
        tag=tag:kafka-reader
        if [[ "$ip" == 10.78.0.1 ]]; then tag=tag:kafka-publisher; fi
        if test -e /run/github-runner; then tag=tag:github-release; fi
        if test -e /run/deny-reader; then tag=tag:app; fi
        name=incus-lab
        if test -e /run/second-host; then name=incus-second; fi
        printf '{"Node":{"StableID":"n-%s","Name":"%s.example.ts.net.","Tags":["%s"],"Addresses":["%s/32"]}}\n' "$name" "$name" "$tag" "$ip"
        ;;
      "serve reset")
        ${ctl} stop fixture-kafka.service
        ;;
      "serve --bg --tls-terminated-tcp=9092 tcp://127.0.0.1:19093")
        test -s "$state"
        # Model a slow tailnet after the setup capture restarts the broker.
        if test -e /persist/fixture-delay && ! test -e /run/fixture-skip; then
          ${pkgs.coreutils}/bin/sleep 30
        fi
        ${ctl} start fixture-kafka.service
        ;;
      "serve status"|"serve status --json")
        if ${ctl} is-active --quiet fixture-kafka.service; then
          echo '{"TCP":{"9092":{"TCPForward":"127.0.0.1:19093","TerminateTLS":"kafka.example.ts.net"}}}'
        else
          echo '{}'
        fi
        ;;
      *) exit 1 ;;
    esac
  '';
in
{
  services.tailscale.package = lib.mkForce provider;
  systemd.services.tailscaled.serviceConfig = {
    Type = lib.mkForce "simple";
    ExecStart = lib.mkForce "${pkgs.coreutils}/bin/sleep infinity";
  };
  # The synthetic CLI reads a state file instead of talking to tailscaled.
  systemd.services.kafka-enrollment.serviceConfig.InaccessiblePaths = lib.mkForce [ ];
  systemd.services.kafka-enrollment.environment.ENROLLMENT_INTERFACE = lib.mkForce "eth0";
  networking.firewall.interfaces.eth0.allowedTCPPorts = [
    9092
    9094
  ];
  systemd.services.fixture-kafka.serviceConfig = {
    ExecStart = "${pkgs.socat}/bin/socat OPENSSL-LISTEN:9092,bind=10.78.0.2,fork,reuseaddr,cert=/persist/kafka/fixture.pem,key=/persist/kafka/fixture.key,verify=0 TCP4:127.0.0.1:19093";
    Restart = "on-failure";
    RestartSec = 1;
  };
}
