{
  lib,
  guest,
}:
let
  policy = builtins.fromJSON (
    builtins.readFile guest.config.environment.etc."t3code/policy.json".source
  );
  browser = (guest.pkgs.callPackage ../guests/t3code/package.nix { }).previewBrowser;
  check =
    guest.config.services.incusGuestPersistence.identityFromIncus
    && guest.config.services.incusGuestPersistence.project == null
    && guest.config.services.incusGuestPersistence.name == null
    && guest.config.networking.hostName == ""
    && guest.config.users.users.t3code.shell == guest.pkgs.bashInteractive
    && builtins.elem "SHELL=${lib.getExe guest.pkgs.bashInteractive}" guest.config.systemd.services.t3code.serviceConfig.Environment
    && policy.schemaVersion == 1
    &&
      policy.settings.defaultRuntimeMode == {
        value = "auto";
        locked = false;
      }
    && builtins.all (feature: builtins.elem feature guest.config.nix.settings.experimental-features) [
      "nix-command"
      "flakes"
    ]
    && guest.config.services.serviceEnrollment.credentials.tailscale.tag == "tag:t3"
    &&
      guest.config.services.serviceEnrollment.credentials.incus-test.endpoint
      == "tailscale-peer:incus-lab"
    && guest.config.services.incusGuestPersistence.instanceType == "container"
    && builtins.stringLength guest.config.environment.etc."enroll-service.json".text > 0
    && guest.config.services.serviceEnrollment.enable
    && guest.config.services.serviceEnrollment.project == null
    && guest.config.services.serviceEnrollment.service == null
    &&
      builtins.attrNames guest.config.services.serviceEnrollment.credentials == [
        "codex"
        "github"
        "incus-test"
        "tailscale"
      ]
    &&
      guest.config.services.incusGuestPersistence.guardedServices == [
        "t3code"
      ]
    && lib.hasInfix "--host 127.0.0.1" guest.config.systemd.services.t3code.serviceConfig.ExecStart
    && builtins.elem guest.pkgs.gh guest.config.systemd.services.t3code.path
    && builtins.elem guest.pkgs.incus guest.config.systemd.services.t3code.path
    && builtins.elem guest.pkgs.incus guest.config.environment.systemPackages
    && builtins.elem guest.pkgs.gh guest.config.environment.systemPackages
    && guest.config.programs.git.enable
    &&
      builtins.all
        (
          host:
          (builtins.head guest.config.programs.git.config).credential.${host}.helper == [
            ""
            "!/run/current-system/sw/bin/gh auth git-credential"
          ]
        )
        [
          "https://github.com"
          "https://gist.github.com"
        ]
    &&
      guest.config.systemd.services.t3code.serviceConfig.BindReadOnlyPaths == [
        "/sys/fs/cgroup/system.slice/t3code.service/io.pressure:/proc/pressure/io"
        "${browser}:/var/lib/t3code/.t3/tools/chrome-headless-shell/linux64/${browser.version}"
      ]
    && builtins.any (
      package: (package.pname or "") == "codex-t3code" && lib.versionAtLeast package.version "0.159.0"
    ) guest.config.systemd.services.t3code.path
    && builtins.elem "service-tailscale-activate.service" guest.config.systemd.services.service-tailscale-serve.requires
    && lib.hasInfix "http://127.0.0.1:3773" guest.config.systemd.services.service-tailscale-serve.script
    && builtins.any (
      command: lib.hasInfix "enroll-service status tailscale" command
    ) guest.config.systemd.services.service-tailscale-serve.serviceConfig.ExecStartPre
    && builtins.any (
      command: lib.hasInfix "guest-state status" command
    ) guest.config.systemd.services.tailscaled.serviceConfig.ExecStartPre
    &&
      guest.config.systemd.services.t3code.serviceConfig.InaccessiblePaths == [
        "/persist"
        "/var/lib/tailscale"
        "/run/tailscale"
        "/dev/incus"
      ]
    && builtins.length guest.config.environment.persistence."/persist".directories == 8
    &&
      guest.config.environment.etc."t3code-skills/incus-observe".source
      == ../guests/t3code/skills/incus-observe
    &&
      guest.config.environment.etc."t3code-skills/incus-test".source == ../guests/t3code/skills/incus-test
    &&
      guest.config.environment.etc."t3code-skills/project-bootstrap".source
      == ../guests/t3code/skills/project-bootstrap
    && builtins.all (package: builtins.elem package guest.config.environment.systemPackages) [
      guest.pkgs.rustToolchain
    ];
in
assert import ./guest-health.nix {
  inherit guest;
  kind = "t3code";
};
assert check;
true
