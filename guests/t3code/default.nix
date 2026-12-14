{
  skills ? { },
}:
{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  home = "/var/lib/t3code";
  server = pkgs.callPackage ./package.nix { };
  codex = pkgs.callPackage ./codex.nix { };
  enrollment = pkgs.callPackage ../../packages/service-enroll/package.nix { };
  checkMount = "${enrollment}/bin/service-enroll prepare";
  persistentDirectories = [
    {
      directory = "${home}/.t3/userdata";
      user = "t3code";
      group = "t3code";
      mode = "0700";
    }
    {
      directory = "${home}/.t3/worktrees";
      user = "t3code";
      group = "t3code";
      mode = "0700";
    }
    {
      directory = "${home}/projects";
      user = "t3code";
      group = "t3code";
      mode = "0700";
    }
    {
      directory = "${home}/.config/gh";
      user = "t3code";
      group = "t3code";
      mode = "0700";
    }
    {
      directory = "${home}/.config/incus";
      user = "t3code";
      group = "t3code";
      mode = "0700";
    }
    {
      directory = "${home}/.codex";
      user = "t3code";
      group = "t3code";
      mode = "0700";
    }
    {
      directory = "/var/lib/tailscale";
      user = "root";
      group = "root";
      mode = "0700";
    }
  ];
in
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/service-enrollment.nix
  ];

  boot.isContainer = true;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "t3code-container-image";
    }
  );

  nix.settings.experimental-features = [
    "nix-command"
    "flakes"
  ];
  # Development builds need more scratch space than fixed application roots.
  nix.settings.min-free = 2 * 1024 * 1024 * 1024;
  nix.settings.max-free = 8 * 1024 * 1024 * 1024;

  # Codex launches login shells that reset the service unit's PATH.
  environment.systemPackages = [
    pkgs.gh
    pkgs.rustToolchain
    pkgs.incus
    pkgs.tailscale
  ];

  # gh authentication and Git HTTPS authentication are separate. Keep the
  # helper declarative so enrollment need not write a disposable ~/.gitconfig.
  programs.git = {
    enable = true;
    config.credential =
      lib.genAttrs
        [
          "https://github.com"
          "https://gist.github.com"
        ]
        (_: {
          helper = [
            ""
            "!/run/current-system/sw/bin/gh auth git-credential"
          ];
        });
  };

  networking.hostName = "";
  networking.firewall = {
    enable = true;
    interfaces.tailscale0.allowedTCPPorts = [ 443 ];
  };
  services.tailscale = {
    enable = true;
    openFirewall = true;
    useRoutingFeatures = "none";
    disableTaildrop = true;
    extraSetFlags = [
      "--ssh=false"
      "--accept-routes=false"
    ];
  };
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    guardedServices = [
      "t3code"
      "tailscaled"
      "t3code-tailscale-resume"
      "t3code-serve"
    ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
    credentials = {
      tailscale = {
        kind = "tailscale";
        binary = "${pkgs.tailscale}/bin/tailscale";
        stateDir = "/var/lib/tailscale";
        uid = 0;
        gid = 0;
        home = "/root";
        tag = "tag:t3";
      };
      codex = {
        kind = "codex";
        binary = "${codex}/bin/codex";
        stateDir = "${home}/.codex";
        uid = 33773;
        gid = 33773;
        inherit home;
      };
      github = {
        kind = "github";
        binary = "${pkgs.gh}/bin/gh";
        stateDir = "${home}/.config/gh";
        uid = 33773;
        gid = 33773;
        inherit home;
      };
      incus-test = {
        kind = "incus-test";
        binary = "${pkgs.incus}/bin/incus";
        stateDir = "${home}/.config/incus";
        uid = 33773;
        gid = 33773;
        inherit home;
        remote = "lab-test";
        endpoint = "tailscale-peer:incus-lab";
      };
    };
  };

  users.groups.t3code.gid = 33773;
  users.users.t3code = {
    isSystemUser = true;
    uid = 33773;
    group = "t3code";
    inherit home;
    createHome = true;
    homeMode = "0700";
    shell = pkgs.bashInteractive;
  };

  environment.persistence."/persist".directories = persistentDirectories;
  environment.etc =
    lib.mapAttrs' (skillName: skillPath: {
      name = "t3code-skills/${skillName}";
      value.source = skillPath;
    }) skills
    // {
      "t3code/policy.json".source = ./policy.json;
    };
  systemd.tmpfiles.rules = [
    "d ${home} 0700 t3code t3code -"
    "d ${home}/.t3 0700 t3code t3code -"
    "d ${home}/.t3/caches 0700 t3code t3code -"
    "d ${home}/.cache 0700 t3code t3code -"
    "d ${home}/.agents 0700 t3code t3code -"
    "d ${home}/.agents/skills 0700 t3code t3code -"
  ]
  ++ lib.mapAttrsToList (
    skillName: _: "L+ ${home}/.agents/skills/${skillName} - - - - /etc/t3code-skills/${skillName}"
  ) skills;

  # Impermanence creates backing paths during activation. Validate the real
  # mount and marker first; missing storage must never fall back to root.
  system.activationScripts.t3codePersistGuard = {
    deps = [
      "users"
      "groups"
      "etc"
    ];
    text = checkMount;
  };
  system.activationScripts.createPersistentStorageDirs.deps = [ "t3codePersistGuard" ];

  # Impermanence bind mounts are required by local-fs.target. The guard runs
  # after persist.mount but before those binds, avoiding a local-fs cycle.
  systemd.services.incus-guest-persistence = {
    after = lib.mkForce [ "persist.mount" ];
    requires = [ "persist.mount" ];
    before = [ "local-fs.target" ];
    unitConfig.DefaultDependencies = false;
  };
  systemd.mounts = lib.mkForce (
    map (entry: {
      where = entry.directory;
      what = "/persist${entry.directory}";
      type = "none";
      options = "bind";
      wantedBy = [ "local-fs.target" ];
      before = [ "local-fs.target" ];
      requires = [ "incus-guest-persistence.service" ];
      after = [ "incus-guest-persistence.service" ];
      unitConfig.DefaultDependencies = false;
    }) persistentDirectories
  );

  systemd.services.t3code = {
    description = "T3 Code server";
    wantedBy = [ "multi-user.target" ];
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    path = [
      codex
      pkgs.gh
      pkgs.incus
      pkgs.git
      pkgs.bash
      pkgs.coreutils
    ];
    serviceConfig = {
      Type = "simple";
      User = "t3code";
      Group = "t3code";
      WorkingDirectory = "${home}/projects";
      Environment = [
        "HOME=${home}"
        "SHELL=${lib.getExe pkgs.bashInteractive}"
        "XDG_CONFIG_HOME=${home}/.config"
        "XDG_DATA_HOME=${home}/.local/share"
        "XDG_CACHE_HOME=${home}/.cache"
        "XDG_STATE_HOME=${home}/.local/state"
        "GH_CONFIG_DIR=${home}/.config/gh"
        "GH_NO_UPDATE_NOTIFIER=1"
        "INCUS_CONF=${home}/.config/incus"
      ];
      ExecStart = "${server}/bin/t3code serve --host 127.0.0.1 --port 3773 --base-dir ${home}/.t3 --no-browser";
      Restart = "on-failure";
      RestartSec = "5s";
      TimeoutStopSec = "60s";
      KillMode = "control-group";
      StandardOutput = "null";
      UMask = "0077";
      NoNewPrivileges = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      PrivateTmp = true;
      CapabilityBoundingSet = "";
      AmbientCapabilities = "";
      ProtectKernelTunables = true;
      ProtectKernelModules = true;
      ProtectControlGroups = true;
      RestrictSUIDSGID = true;
      LockPersonality = true;
      # T3 v0.1.15 reads host-wide /proc/pressure/io. An idle QEMU io_uring
      # waiter can make that look overloaded while this service has no I/O
      # stalls. Show T3 its own cgroup PSI instead, including Codex children.
      BindReadOnlyPaths = [
        "/sys/fs/cgroup/system.slice/t3code.service/io.pressure:/proc/pressure/io"
      ];
      ReadWritePaths = [
        "${home}/.t3/userdata"
        "${home}/.t3/worktrees"
        "${home}/projects"
        "${home}/.config/gh"
        "${home}/.config/incus"
        "${home}/.codex"
        "${home}/.cache"
        "${home}/.t3/caches"
      ];
      # Hide raw backing storage and Tailscale runtime paths from this unit.
      # Codex children still share T3's mounted state; this is not agent isolation.
      InaccessiblePaths = [
        "/persist"
        "/var/lib/tailscale"
        "/run/tailscale"
        "/dev/incus"
      ];
    };
  };

  systemd.services.t3code-serve = {
    description = "Configure T3 Code Tailscale Serve";
    wantedBy = [ "multi-user.target" ];
    requires = [ "t3code.service" ];
    wants = [ "t3code-tailscale-resume.service" ];
    after = [
      "t3code-tailscale-resume.service"
      "t3code.service"
    ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStartPre = "${pkgs.tailscale}/bin/tailscale serve reset";
      ExecStart = "${pkgs.tailscale}/bin/tailscale serve --bg --https=443 http://127.0.0.1:3773";
      Restart = "on-failure";
      RestartSec = "30s";
      TimeoutStartSec = "30s";
    };
  };

  # tailscaled loads its persisted key on boot, but the NixOS module only runs
  # `tailscale up` automatically when an auth key file is supplied. Resume an
  # existing identity without storing an enrollment key in the image.
  systemd.services.t3code-tailscale-resume = {
    description = "Resume persisted T3 Code Tailscale identity";
    wantedBy = [ "multi-user.target" ];
    requires = [ "tailscaled.service" ];
    after = [ "tailscaled.service" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStartPre = "${pkgs.coreutils}/bin/test -s /var/lib/tailscale/tailscaled.state";
      ExecStart = "${enrollment}/bin/service-enroll resume tailscale";
      Restart = "on-failure";
      RestartSec = "30s";
      TimeoutStartSec = "45s";
    };
  };

  system.stateVersion = "26.11";
}
