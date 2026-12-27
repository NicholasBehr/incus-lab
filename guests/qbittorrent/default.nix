{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  media = pkgs.callPackage ../../packages/qb-media/package.nix { };
  helper = "${media}/bin/qb-media";
  uid = 984;
  publisher = 985;
  resolver = pkgs.writeText "torrent-resolv.conf" ''
    nameserver 1.1.1.1
    nameserver 9.9.9.9
  '';
  nss = pkgs.writeText "torrent-nsswitch.conf" ''
    passwd: files
    group: files
    hosts: files dns
    services: files
  '';
  sandbox = {
    NoNewPrivileges = true;
    CapabilityBoundingSet = "";
    ProtectSystem = "strict";
    ProtectHome = true;
    PrivateTmp = true;
    RestrictSUIDSGID = true;
    RestrictNamespaces = true;
  };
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
      name = "qbittorrent-container-image";
    }
  );
  networking.hostName = "";
  services.openssh.enable = false;
  environment.systemPackages = [
    pkgs.curl
    pkgs.jq
  ];
  users.groups.qbittorrent.gid = uid;
  users.users.qbittorrent = {
    inherit uid;
    group = "qbittorrent";
    isSystemUser = true;
  };
  users.groups.qb-media.gid = publisher;
  users.users.qb-media = {
    uid = publisher;
    group = "qb-media";
    extraGroups = [ "qbittorrent" ];
    isSystemUser = true;
  };

  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    instanceType = "container";
    scratch = true;
    guardedServices = [
      "qb-state"
      "qbittorrent"
      "qb-media"
    ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
  };
  services.serviceTailscale = {
    enable = true;
    stateDirectory = "/persist/tailscale";
    tag = "tag:qbittorrent";
    exitNode = "100.115.67.92";
    acceptDNS = false;
    serve."/" = "http://127.0.0.1:8080";
    upstreamServices = [ "qbittorrent.service" ];
  };
  networking.firewall.enable = true;
  networking.nftables = {
    enable = true;
    tables.qb-guard = {
      family = "inet";
      content = ''
        chain input {
          type filter hook input priority filter - 20; policy accept;
          iifname != "lo" tcp dport 8080 drop
        }
        chain output {
          type filter hook output priority filter - 20; policy accept;
          meta skuid ${toString publisher} oifname "lo" ip daddr 127.0.0.1 tcp dport 8080 accept
          meta skuid ${toString publisher} counter reject
          meta skuid != ${toString uid} return
          oifname "lo" ip saddr 127.0.0.1 tcp sport 8080 ct state established accept
          oifname "tailscale0" ip daddr != 100.64.0.0/10 accept
          oifname "tailscale0" ip6 daddr 2000::/3 accept
          counter reject
        }
      '';
    };
  };

  services.guestHealth = {
    units = [
      "qbittorrent"
      "nftables"
    ];
    checks.scratch = [
      "/run/current-system/sw/bin/guest-scratch"
      "status"
    ];
    checks.application = [
      "${pkgs.util-linux}/bin/runuser"
      "-u"
      "qb-media"
      "--"
      helper
      "health"
    ];
  };
  systemd.services.qb-state = {
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = [
        "${helper} prepare-media"
        "${pkgs.coreutils}/bin/install -d -m 0750 -o qbittorrent -g qbittorrent /persist/qbittorrent /scratch/downloads /scratch/incomplete"
      ];
    };
  };
  # systemd opens stdout before RuntimeDirectory is created. Only root
  # may replace its target, even across repeated service starts.
  systemd.tmpfiles.rules = [ "d /run/qb-private 0700 root root -" ];
  systemd.services.qbittorrent = {
    wantedBy = [ "multi-user.target" ];
    requires = [
      "qb-state.service"
      "nftables.service"
    ];
    after = [
      "qb-state.service"
      "nftables.service"
    ];
    serviceConfig = sandbox // {
      User = "qbittorrent";
      Group = "qbittorrent";
      UMask = "0027";
      Environment = "HOME=/persist/qbittorrent";
      ExecStartPre = lib.mkAfter [ "${helper} init ${./initial.conf}" ];
      ExecStart = "${pkgs.qbittorrent-nox}/bin/qbittorrent-nox --profile=/persist/qbittorrent --confirm-legal-notice --webui-port=8080";
      Restart = "on-failure";
      RestartSec = 5;
      TimeoutStopSec = 300;
      ReadWritePaths = [
        "/persist/qbittorrent"
        "/scratch/downloads"
        "/scratch/incomplete"
      ];
      InaccessiblePaths = [
        "-/data"
        "-/run/systemd/resolve"
        "-/run/dbus"
        "-/dev/incus"
      ];
      BindReadOnlyPaths = [
        "${resolver}:/etc/resolv.conf"
        "${nss}:/etc/nsswitch.conf"
      ];
      # qBittorrent prints its first-session password on stdout.
      RuntimeDirectory = "qb-console";
      RuntimeDirectoryMode = "0700";
      StandardOutput = "truncate:/run/qb-private/startup";
      StandardError = "journal";
    };
  };
  systemd.services.qb-media = {
    requires = [
      "qbittorrent.service"
      "nftables.service"
    ];
    after = [
      "qbittorrent.service"
      "nftables.service"
    ];
    unitConfig = {
      ConditionPathIsMountPoint = "/data";
      ConditionPathExists = "/sys/class/net/eth0";
    };
    serviceConfig = sandbox // {
      Type = "oneshot";
      User = "qb-media";
      Group = "qb-media";
      UMask = "0022";
      ExecStart = "${helper} publish";
      ReadWritePaths = [ "/data" ];
      TimeoutStartSec = "infinity";
    };
  };
  systemd.paths.qb-media = {
    wantedBy = [ "multi-user.target" ];
    pathConfig.PathChanged = "/run/qb-console/completed";
  };
  systemd.timers.qb-media = {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnBootSec = "30s";
      OnUnitInactiveSec = "1min";
    };
  };
  system.stateVersion = "26.11";
}
