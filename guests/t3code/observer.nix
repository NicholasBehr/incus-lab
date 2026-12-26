{ pkgs, ... }:
let
  events = pkgs.callPackage ../../packages/event-publisher/package.nix { };
  cli = pkgs.writeShellScriptBin "observe" ''
    export PATH=${events}/bin:$PATH
    exec ${events.observer}/bin/observe "$@"
  '';
  enroll = pkgs.writeShellScriptBin "observe-enroll" ''
    export PATH=/run/current-system/sw/bin
    exec ${events.observer}/bin/observe-enroll "$@"
  '';
  creds = slot: [ "client:/persist/observer-client/${slot}" ];
  server = pkgs.callPackage ./package.nix { };
  hardening = {
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ProtectHome = true;
    PrivateTmp = true;
    UMask = "0027";
    User = "observer";
    Group = "t3code";
    InaccessiblePaths = [
      "/persist"
      "/var/lib/t3code"
    ];
  };
  dependencies = {
    requires = [ "incus-guest-persistence.service" ];
    after = [
      "incus-guest-persistence.service"
      "network.target"
    ];
  };
in
{
  users.users.observer = {
    uid = 33774;
    isSystemUser = true;
    group = "t3code";
  };
  services.serviceEnrollment.providers.kafka.binary = pkgs.writeShellScript "enroll-observer" ''
    set -eu
    case "$1" in
      status)
        slot=$(${enroll}/bin/observe-enroll status)
        if [[ $slot == none ]]; then
          echo "kafka: optional, automatic diagnostics can incur model charges"
          exit 1
        fi
        echo "kafka: observer enrolled"
        ;;
      enroll)
        echo "Automatic diagnostics can incur model charges" >&2
        exec ${enroll}/bin/observe-enroll enable
        ;;
    esac
  '';
  environment.systemPackages = [
    cli
    enroll
  ];
  environment.etc."observe-rules.json".text = builtins.toJSON [
    {
      name = "backup-failure";
      topic = "backup";
      condition = "failed";
      sustain = 0;
      cooldown = 3600;
    }
    {
      name = "unhealthy";
      topic = "health";
      condition = "unhealthy";
      sustain = 300;
      cooldown = 3600;
    }
  ];
  systemd.timers.observe-renew = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "10min";
      OnUnitActiveSec = "12h";
      RandomizedDelaySec = "15min";
    };
  };
  systemd.services.observe-renew = dependencies // {
    unitConfig.ConditionPathExists = [
      "/persist/observer-client/current/password"
      "/sys/class/net/eth0"
    ];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${enroll}/bin/observe-enroll renew";
      TimeoutStartSec = 240;
    };
  };
  systemd.services."observe-probe@" = dependencies // {
    serviceConfig = hardening // {
      Type = "oneshot";
      LoadCredential = creds "%i";
      ExecStart = "${events}/bin/events _observe incus-lab /etc/ssl/certs/ca-certificates.crt";
      StandardInput = "data";
      StandardInputText = ''{"probe":true}'';
      TimeoutStartSec = 85;
    };
  };
  systemd.services.observe-feed = dependencies // {
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExists = [
      "/persist/observer-client/current/password"
      "/sys/class/net/eth0"
    ];
    serviceConfig = hardening // {
      LoadCredential = creds "current";
      ExecStart = "${cli}/bin/observe _feed";
      Restart = "always";
      RestartSec = "15s";
      ReadWritePaths = [ "/var/lib/incus-observe" ];
    };
  };
  systemd.services.observe-dispatch = {
    wantedBy = [ "multi-user.target" ];
    after = [
      "t3code.service"
      "observe-feed.service"
    ];
    requires = [ "t3code.service" ];
    unitConfig.ConditionPathExists = [
      "/persist/observer-client/current/password"
      "/sys/class/net/eth0"
    ];
    path = [
      server
      pkgs.curl
      pkgs.coreutils
    ];
    serviceConfig = {
      User = "t3code";
      Group = "t3code";
      Environment = [ "HOME=/var/lib/t3code" ];
      ExecStart = "${cli}/bin/observe _dispatch";
      UMask = "0077";
      Restart = "always";
      RestartSec = "15s";
      ProtectSystem = "strict";
      NoNewPrivileges = true;
      InaccessiblePaths = [
        "/persist"
        "/run/tailscale"
        "/dev/incus"
      ];
      ReadWritePaths = [ "/var/lib/t3code/.t3/userdata" ];
    };
  };
}
