# Shared host/guest provider lifecycle. Generic guest-state has no Tailscale dependency.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.serviceTailscale;
  guest = config.services.incusGuestPersistence.enable or false;
  servePort = if cfg.tlsTerminatedUpstream != null then cfg.tlsTerminatedPort else 443;
  httpsListener = cfg.serve != { } || cfg.tlsTerminatedUpstream != null;
  hasServe = httpsListener || cfg.tcpForwards != { };
  enrollment = pkgs.callPackage ../../packages/enroll-service/package.nix { };
  state = pkgs.callPackage ../../packages/guest-state/package.nix { };
  tailscale = "${config.services.tailscale.package}/bin/tailscale";
  status = "${enrollment}/bin/enroll-service status tailscale";
  runtimeStatus = lib.optional guest "${state}/bin/guest-state status";
  runtimeRequires = lib.optional guest "incus-guest-persistence.service";
  # Offline release checks have no NIC. Require an Ethernet interface in
  # PID 1's namespace, without depending on a lease or a connected route.
  # Use a separate condition from application-specific ConditionPathExists.
  guestNetwork = lib.mkIf guest "/sys/class/net/e*";
  hostname =
    if guest then
      "$(${state}/bin/guest-state identity | ${pkgs.jq}/bin/jq -er .name)"
    else
      lib.escapeShellArg config.networking.hostName;
  upFlags = lib.escapeShellArgs (
    [
      "--advertise-tags=${cfg.tag}"
      "--accept-routes=false"
      "--accept-dns=${lib.boolToString cfg.acceptDNS}"
      "--ssh=${lib.boolToString cfg.ssh}"
      "--netfilter-mode=${cfg.netfilterMode}"
    ]
    ++ lib.optional (cfg.exitNode != null) "--exit-node=${cfg.exitNode}"
  );
  activate = pkgs.writeShellScript "activate-service-tailscale" ''
    set -eu
    test "$(${pkgs.coreutils}/bin/realpath ${lib.escapeShellArg cfg.stateDirectory})" = ${lib.escapeShellArg cfg.stateDirectory}
    test "$(${pkgs.coreutils}/bin/stat -c '%u:%g:%a' ${lib.escapeShellArg cfg.stateDirectory})" = 0:0:700
    test "$(${pkgs.util-linux}/bin/findmnt -rn -T ${lib.escapeShellArg cfg.stateDirectory} -o MAJ:MIN,FSTYPE)" = "$(${pkgs.util-linux}/bin/findmnt -rn -M /persist -o MAJ:MIN,FSTYPE)"
    test -s ${lib.escapeShellArg "${cfg.stateDirectory}/tailscaled.state"}
    # A machine key alone is not enrollment. Never initiate or replace an
    # interactive login, nor disturb a node waiting for device approval.
    ${tailscale} status --json | ${pkgs.jq}/bin/jq -e '
      .HaveNodeKey == true and
      (.BackendState == "Running" or .BackendState == "Stopped" or
       .BackendState == "Starting" or .BackendState == "NoState")' >/dev/null
    ${tailscale} up --timeout=30s --hostname=${hostname} ${upFlags}
    exec ${status}
  '';
in
{
  imports = [ ./service-enrollment.nix ];
  options.services.serviceTailscale = {
    enable = lib.mkEnableOption "shared service Tailscale lifecycle";
    stateDirectory = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/tailscale";
    };
    exitNode = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Tailscale IP of the exit node selected on activation.";
    };
    tag = lib.mkOption { type = lib.types.strMatching "tag:[A-Za-z0-9-]+"; };
    ssh = lib.mkOption {
      type = lib.types.bool;
      default = false;
    };
    acceptDNS = lib.mkOption {
      type = lib.types.bool;
      default = true;
    };
    netfilterMode = lib.mkOption {
      type = lib.types.enum [
        "on"
        "off"
        "nodivert"
      ];
      default = "on";
    };
    serve = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "HTTPS 443 path-to-upstream map for this service's single Serve endpoint.";
    };
    tcpForwards = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Tailnet TCP port-to-upstream map; preserves application TLS/client certificates.";
    };
    tlsTerminatedUpstream = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Local TCP upstream for TLS-terminated forwarding on the selected tailnet port.";
    };
    tlsTerminatedPort = lib.mkOption {
      type = lib.types.port;
      default = 443;
      description = "Tailnet TCP port for the TLS-terminated upstream.";
    };
    upstreamServices = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Application units required before configuring Serve.";
    };
  };
  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = lib.hasPrefix "/" cfg.stateDirectory && !(lib.hasSuffix "/" cfg.stateDirectory);
        message = "serviceTailscale requires an absolute canonical state directory";
      }
      {
        assertion = builtins.all (path: lib.hasPrefix "/" path) (builtins.attrNames cfg.serve);
        message = "serviceTailscale Serve routes must begin with /";
      }
      {
        assertion =
          builtins.all (port: builtins.match "[1-9][0-9]{0,4}" port != null && lib.toInt port <= 65535) (
            builtins.attrNames cfg.tcpForwards
          )
          && !(httpsListener && builtins.hasAttr (toString servePort) cfg.tcpForwards)
          && !(cfg.serve != { } && cfg.tlsTerminatedUpstream != null);
        message = "serviceTailscale requires valid TCP ports without a Serve port conflict";
      }
    ];
    services.serviceEnrollment = {
      enable = true;
      credentials.tailscale = {
        kind = "tailscale";
        binary = tailscale;
        stateDir = cfg.stateDirectory;
        home = cfg.stateDirectory;
        hostname = if guest then "" else config.networking.hostName;
        inherit (cfg) tag acceptDNS netfilterMode;
        tailscaleSSH = cfg.ssh;
      };
    };
    services.tailscale = {
      # One package selection for daemon, CLI, enrollment, activation and Serve,
      # inherited by host and every guest. Normally upgraded via flake.lock.
      package = pkgs.tailscale;
      enable = true;
      openFirewall = true;
      useRoutingFeatures = "none";
      disableTaildrop = true;
      extraDaemonFlags = [ "--state=${cfg.stateDirectory}/tailscaled.state" ];
      # Activation owns settings; no independent setters race interactive enrollment.
      extraSetFlags = [ ];
    };
    networking.firewall.interfaces.tailscale0.allowedTCPPorts =
      lib.optional httpsListener servePort ++ map lib.toInt (builtins.attrNames cfg.tcpForwards);
    systemd.services.tailscaled = {
      unitConfig.ConditionPathExistsGlob = guestNetwork;
      requires = runtimeRequires;
      after = runtimeRequires;
      unitConfig.RequiresMountsFor = [ cfg.stateDirectory ];
      serviceConfig.ExecStartPre = runtimeStatus;
      preStart = "${pkgs.coreutils}/bin/install -d -m 0700 ${lib.escapeShellArg cfg.stateDirectory}";
    };
    systemd.services.service-tailscale-activate = {
      unitConfig.ConditionPathExistsGlob = guestNetwork;
      wantedBy = [ "multi-user.target" ];
      requires = [ "tailscaled.service" ] ++ runtimeRequires;
      after = [ "tailscaled.service" ] ++ runtimeRequires;
      partOf = [ "tailscaled.service" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStartPre = runtimeStatus;
        ExecStart = activate;
        Restart = "on-failure";
        RestartSec = "30s";
        TimeoutStartSec = "45s";
      };
    };
    systemd.services.service-tailscale-serve = lib.mkIf hasServe {
      unitConfig.ConditionPathExistsGlob = guestNetwork;
      wantedBy = [ "multi-user.target" ];
      requires = [ "service-tailscale-activate.service" ] ++ cfg.upstreamServices ++ runtimeRequires;
      after = [ "service-tailscale-activate.service" ] ++ cfg.upstreamServices ++ runtimeRequires;
      partOf = [
        "tailscaled.service"
        "service-tailscale-activate.service"
      ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStartPre = runtimeStatus ++ [ status ];
        Restart = "on-failure";
        RestartSec = "30s";
        TimeoutStartSec = "45s";
      };
      script = ''
        ${tailscale} serve reset
        ${lib.optionalString (cfg.tlsTerminatedUpstream != null)
          "${tailscale} serve --bg --tls-terminated-tcp=${toString servePort} ${lib.escapeShellArg cfg.tlsTerminatedUpstream}"
        }
        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (
            path: upstream:
            "${tailscale} serve --bg --https=443 --set-path=${lib.escapeShellArg path} ${lib.escapeShellArg upstream}"
          ) cfg.serve
        )}
        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (
            port: upstream: "${tailscale} serve --bg --tcp=${port} ${lib.escapeShellArg upstream}"
          ) cfg.tcpForwards
        )}
      '';
    };
  };
}
