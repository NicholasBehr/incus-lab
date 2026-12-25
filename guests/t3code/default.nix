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
  browser = server.previewBrowser;
  codex = pkgs.callPackage ./codex.nix { };
  checkMount = "${
    pkgs.callPackage ../../packages/guest-state/package.nix { }
  }/bin/guest-state status";
  persistentDirectories = [
    {
      directory = "/var/lib/incus-observe";
      user = "observer";
      group = "t3code";
      mode = "0750";
    }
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
    ./observer.nix
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/guest-health.nix
    ../../modules/nixos/service-tailscale.nix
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
    config.services.tailscale.package
  ];
  fonts.packages = [ pkgs.dejavu_fonts ];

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

  services.guestHealth = {
    units = [ "t3code" ];
    checks = {
      application = [
        "${pkgs.curl}/bin/curl"
        "--max-time"
        "10"
        "--fail"
        "--silent"
        "--output"
        "/dev/null"
        "http://127.0.0.1:3773/"
      ];
    };
  };
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    guardedServices = [
      "t3code"
    ];
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:t3";
    stateDirectory = "/var/lib/tailscale";
    serve."/" = "http://127.0.0.1:3773";
    upstreamServices = [ "t3code.service" ];
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
    credentials = {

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
    # InaccessiblePaths must also resolve when an offline boot skips tailscaled.
    "d /run/tailscale 0755 root root -"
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
        # T3 checks this versioned path before attempting a first-use download.
        "${browser}:${home}/.t3/tools/chrome-headless-shell/linux64/${browser.version}"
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

  system.stateVersion = "26.11";
}
