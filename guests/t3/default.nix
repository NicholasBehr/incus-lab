{
  pkgs,
  lib,
  codex,
  ...
}:
let
  t3 = pkgs.callPackage ../../pkgs/t3-headless.nix { };
  incusEnroll = pkgs.writeShellApplication {
    name = "t3-incus-enroll";
    runtimeInputs = [
      pkgs.incus
      pkgs.coreutils
      pkgs.util-linux
      pkgs.gnugrep
    ];
    text = builtins.readFile ./incus-enroll.sh;
  };
  home = "/var/lib/t3code";
in
{
  system.stateVersion = "26.05";
  system.installer.channel.enable = false;
  networking = {
    hostName = "t3";
    useDHCP = true;
    firewall = {
      enable = true;
      allowedUDPPorts = [ 41641 ];
      interfaces.tailscale0.allowedTCPPorts = [ 443 ];
      trustedInterfaces = [ ];
    };
  };
  services = {
    openssh.enable = false;
    qemuGuest.enable = true;
    tailscale = {
      enable = true;
      openFirewall = false;
      extraDaemonFlags = [
        "--state=/persist/tailscale/tailscaled.state"
        "--statedir=/persist/tailscale"
      ];
    };
  };

  # An Incus custom block volume on fast supplies state. Missing state stops
  # the boot rather than silently creating a new Tailscale or T3 identity.
  fileSystems."/persist" = {
    device = "/dev/disk/by-label/t3-persist";
    fsType = "ext4";
    neededForBoot = true;
    options = [
      "nodev"
      "nosuid"
      "x-systemd.device-timeout=10s"
    ];
  };
  users = {
    groups.t3code.gid = 994;
    users = {
      root = {
        hashedPassword = "!";
        initialHashedPassword = lib.mkForce null;
      };
      t3code = {
        isSystemUser = true;
        group = "t3code";
        uid = 996;
        inherit home;
        createHome = false;
      };
    };
  };
  systemd.services = {
    tailscaled = {
      requires = [ "t3-state.service" ];
      after = [ "t3-state.service" ];
    };
    t3-state = {
      description = "Check and prepare persistent T3 state";
      requires = [ "persist.mount" ];
      after = [ "persist.mount" ];
      # The bind mount belongs to local-fs.target; prepare its source before
      # basic.target so systemd does not break the mount's ordering cycle.
      unitConfig.DefaultDependencies = false;
      serviceConfig.Type = "oneshot";
      serviceConfig.RemainAfterExit = true;
      path = [ pkgs.coreutils ];
      script = ''
        test "$(stat -c %a /persist)" = 700
        ${pkgs.coreutils}/bin/install -d -m 0700 -o root -g root /persist/tailscale
        ${pkgs.coreutils}/bin/install -d -m 0700 -o t3code -g t3code /persist/t3code
      '';
    };
    t3code = {
      description = "T3 Code on loopback for Tailscale Serve";
      wantedBy = [ "multi-user.target" ];
      requires = [
        "var-lib-t3code.mount"
        "tailscaled.service"
      ];
      after = [
        "var-lib-t3code.mount"
        "tailscaled.service"
      ];
      path = [
        codex
        pkgs.incus
        pkgs.git
        pkgs.bashInteractive
      ];
      environment.HOME = home;
      serviceConfig = {
        User = "t3code";
        Group = "t3code";
        WorkingDirectory = home;
        ExecStart = "${t3}/bin/t3 serve --host 127.0.0.1 --port 3773";
        Restart = "on-failure";
        RestartSec = 5;
        UMask = "0077";
        # Foreground T3 can print a one-time pairing credential at startup.
        StandardOutput = "null";
        StandardError = "null";
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = [ home ];
        InaccessiblePaths = [
          "/persist"
          "/run/tailscale"
          "/nix/var/nix/daemon-socket"
        ];
        NoNewPrivileges = true;
        CapabilityBoundingSet = "";
        PrivateDevices = true;
        PrivateTmp = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
          "AF_NETLINK"
        ];
        MemoryMax = "2G";
        TasksMax = 256;
      };
    };
  };
  systemd.mounts = [
    {
      what = "/persist/t3code";
      where = home;
      type = "none";
      options = "bind,nodev,nosuid";
      requires = [ "t3-state.service" ];
      after = [ "t3-state.service" ];
    }
  ];

  environment = {
    systemPackages = [
      t3
      pkgs.git
      pkgs.incus
      incusEnroll
      codex
    ];
    etc."codex/skills/incus-test-deploy/SKILL.md" = {
      source = ./skills/incus-test-deploy/SKILL.md;
      # Codex does not discover this admin skill through NixOS's /etc symlink.
      mode = "0444";
    };
    etc."t3code/policy.json".text = builtins.toJSON {
      schemaVersion = 1;
      organization = "T3 lab";
      settings.defaultRuntimeMode = {
        value = "auto-accept-edits";
        locked = true;
      };
      limits = {
        maxRuntimeMode = "auto";
        providers.allowedDrivers = [ "codex" ];
        providers.instances.codex = {
          binaryPath = lib.getExe codex;
          locked = true;
        };
        updates.mode = "off";
        connect = false;
        previewTunnel = false;
        webhookTasks = false;
        telemetry = false;
      };
    };
  };
  virtualisation.incus.agent.enable = true;
  nix.settings = {
    experimental-features = [
      "nix-command"
      "flakes"
    ];
    trusted-users = [ "root" ];
    allowed-users = [ "root" ];
  };
  documentation.nixos.enable = false;
}
