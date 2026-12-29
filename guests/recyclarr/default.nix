{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  dir = "/persist/recyclarr";
  credentials = "${dir}/secrets.yml";
  offlineSecrets = pkgs.writeText "offline-secrets.yml" (
    builtins.toJSON {
      RADARR_URL = "https://radarr.invalid";
      SONARR_URL = "https://sonarr.invalid";
      RADARR_API_KEY = "offline";
      SONARR_API_KEY = "offline";
    }
  );
  tools = pkgs.callPackage ../../packages/media-library/package.nix { };
  policy = pkgs.writeShellScriptBin "media-policy" ''
    export PATH=${lib.makeBinPath [ pkgs.curl ]}
    exec ${tools}/bin/media-library policy "$@"
  '';
  cli = lib.getExe pkgs.recyclarr;
  profile = "/etc/recyclarr/recyclarr.yml";
  localProvider = pkgs.writeTextDir "metadata.json" "{}";
  settings = (pkgs.formats.yaml { }).generate "settings.yml" {
    resource_providers =
      map
        (type: {
          inherit type;
          name = "offline-${type}";
          path = "${localProvider}";
          replace_default = true;
        })
        [
          "trash-guides"
          "config-templates"
        ];
  };
  environment = {
    HOME = dir;
    RECYCLARR_CONFIG_DIR = dir;
    DOTNET_PROCESSOR_COUNT = "1";
  };
  service = {
    Type = "oneshot";
    User = "recyclarr";
    Group = "recyclarr";
    UMask = "0077";
    NoNewPrivileges = true;
    WorkingDirectory = dir;
  };
in
{
  imports = [
    (modulesPath + "/virtualisation/lxc-container.nix")
    (modulesPath + "/virtualisation/lxc-image-metadata.nix")
    ../../modules/nixos/guest-persistence.nix
    ../../modules/nixos/guest-health.nix
    ../../modules/nixos/service-tailscale.nix
    (import ../../modules/nixos/media-enrollment.nix {
      role = "recyclarr";
      account = "recyclarr";
    })
  ];
  boot.isContainer = true;
  system.installer.channel.enable = false;
  system.build.tarball = lib.mkForce (
    import ../../lib/container-image.nix {
      inherit pkgs;
      system = config.system.build.toplevel;
      name = "recyclarr-container-image";
    }
  );
  networking.hostName = "";
  networking.firewall.enable = true;
  services.openssh.enable = false;
  users.users.recyclarr = {
    isSystemUser = true;
    uid = 1906;
    group = "recyclarr";
  };
  users.groups.recyclarr.gid = 1906;
  environment.etc."recyclarr/recyclarr.yml".source = ./recyclarr.yml;
  environment.systemPackages = [
    pkgs.recyclarr
    policy
  ];
  services.incusGuestPersistence = {
    enable = true;
    identityFromIncus = true;
    project = null;
    name = null;
    instanceType = "container";
    guardedServices = [
      "recyclarr-state"
      "media-policy-audit"
      "recyclarr-check"
      "recyclarr"
    ];
  };
  services.serviceTailscale = {
    enable = true;
    tag = "tag:recyclarr";
    stateDirectory = "/persist/tailscale";
  };
  services.serviceEnrollment = {
    enable = true;
    project = null;
    service = null;
    instanceType = "container";
  };
  systemd.services.recyclarr-state = {
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = "${pkgs.coreutils}/bin/install -d -m 0700 -o recyclarr -g recyclarr ${dir}";
    };
  };
  systemd.services.recyclarr-check = {
    wantedBy = [ "multi-user.target" ];
    requires = [ "recyclarr-state.service" ];
    after = [ "recyclarr-state.service" ];
    environment = environment // {
      RECYCLARR_CONFIG_DIR = "/run/recyclarr-check";
    };
    serviceConfig = service // {
      RemainAfterExit = true;
      RuntimeDirectory = "recyclarr-check";
      RestrictAddressFamilies = [ "AF_UNIX" ];
      ExecStartPre = [
        "${pkgs.coreutils}/bin/mkdir -p ${dir}/state"
        ''${pkgs.findutils}/bin/find ${dir}/state -name '*-mappings.json' -exec ${pkgs.jq}/bin/jq -se 'length > 0 and all(.mappings | type == "array")' {} +''
        "${pkgs.coreutils}/bin/ln -sfn ${offlineSecrets} /run/recyclarr-check/secrets.yml"
        "${pkgs.coreutils}/bin/ln -sfn ${settings} /run/recyclarr-check/settings.yml"
        "${pkgs.coreutils}/bin/ln -sfn ${profile} /run/recyclarr-check/recyclarr.yml"
      ];
    };
    # Recyclarr returns zero even when it rejects every instance.
    script = ''
      set -o pipefail
      ${cli} config list local | ${pkgs.gnugrep}/bin/grep -F '1 Radarr and 1 Sonarr instances'
    '';
  };
  systemd.services.recyclarr = {
    requires = [ "recyclarr-check.service" ];
    wants = [ "network-online.target" ];
    after = [
      "recyclarr-check.service"
      "network-online.target"
    ];
    unitConfig = {
      ConditionPathExistsGlob = "/sys/class/net/e*";
      ConditionPathExists = credentials;
    };
    inherit environment;
    path = [ pkgs.gitMinimal ];
    serviceConfig = service // {
      ExecStart = "${cli} sync --config ${profile}";
      ExecStartPost = "${policy}/bin/media-policy reconcile";
      TimeoutStartSec = "20min";
    };
  };
  systemd.services.media-policy-audit = {
    wants = [ "network-online.target" ];
    requires = [ "recyclarr-check.service" ];
    after = [
      "recyclarr-check.service"
      "recyclarr.service"
      "network-online.target"
    ];
    unitConfig = {
      ConditionPathExistsGlob = "/sys/class/net/e*";
      ConditionPathExists = credentials;
    };
    serviceConfig = service // {
      ExecStart = "${policy}/bin/media-policy audit";
      TimeoutStartSec = "5min";
    };
  };
  systemd.timers.media-policy-audit = {
    wantedBy = [ "timers.target" ];
    unitConfig.ConditionPathExistsGlob = "/sys/class/net/e*";
    timerConfig.OnCalendar = "hourly";
  };
  systemd.paths.recyclarr = {
    wantedBy = [ "multi-user.target" ];
    unitConfig.ConditionPathExistsGlob = "/sys/class/net/e*";
    pathConfig.PathChanged = credentials;
  };
  systemd.timers.recyclarr = {
    wantedBy = [ "timers.target" ];
    unitConfig.ConditionPathExistsGlob = "/sys/class/net/e*";
    timerConfig = {
      OnCalendar = "daily";
      RandomizedDelaySec = "30min";
      Persistent = true;
    };
  };
  services.guestHealth = {
    units = [ "recyclarr-state" ];
    checks.application = [
      "${pkgs.systemd}/bin/systemctl"
      "is-active"
      "--quiet"
      "recyclarr-check"
    ];
  };
  system.stateVersion = "26.11";
}
