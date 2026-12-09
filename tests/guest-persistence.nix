{ pkgs }:
pkgs.testers.runNixOSTest {
  name = "guest-persistence";
  nodes.machine = { ... }: {
    imports = [ ../modules/nixos/guest-persistence.nix ];
    services.incusGuestPersistence = {
      enable = true;
      project = "test";
      name = "guard-fixture";
      instanceType = "container";
      secondary = true;
      guardedServices = [ "guarded-app" ];
    };
    systemd.services.guarded-app = {
      serviceConfig.Type = "oneshot";
      script = "touch /run/guarded-app-started";
    };
  };
  nodes.runtime = { ... }: {
    imports = [
      ../modules/nixos/guest-persistence.nix
      ../modules/nixos/service-enrollment.nix
    ];
    services.incusGuestPersistence = {
      enable = true;
      identityFromIncus = true;
      project = null;
      name = null;
      instanceType = "container";
      guardedServices = [ "guarded-app" ];
    };
    services.serviceEnrollment = {
      enable = true;
      instanceType = "container";
    };
    systemd.services.guarded-app = {
      serviceConfig.Type = "oneshot";
      script = "touch /run/guarded-app-started";
    };
    systemd.services.guest-api = {
      wantedBy = [ "multi-user.target" ];
      script = "${pkgs.python3}/bin/python3 ${./guest-api-fixture.py}";
    };
  };
  nodes.host = { config, pkgs, ... }: {
    imports = [ ../modules/nixos/service-enrollment.nix ];
    networking.hostName = "enroll-host";
    virtualisation.fileSystems."/persist" = {
      device = "enroll-fixture";
      fsType = "tmpfs";
      neededForBoot = true;
    };
    users.users.operator = {
      isNormalUser = true;
      uid = 1234;
      group = "users";
      home = "/persist/operator";
    };
    systemd.tmpfiles.rules = [
      "d /persist/operator 0700 operator users -"
      "d /persist/operator/.config 0700 operator users -"
      "d /persist/operator/.config/gh 0700 operator users -"
      "d /persist/borg 0700 root root -"
    ];
    environment.systemPackages = [ pkgs.util-linux ];
    services.serviceEnrollment = {
      enable = true;
      instanceType = "host";
      service = config.networking.hostName;
      credentials.borg = {
        kind = "borg";
        binary = "${pkgs.openssh}/bin/ssh-keygen";
        home = "/root";
        stateDir = "/persist/borg";
      };
      credentials.github = {
        kind = "github";
        user = "operator";
        home = "/persist/operator";
        stateDir = "/persist/operator/.config/gh";
        gitCredentialHelper = true;
        binary = toString (
          pkgs.writeShellScript "synthetic-github" ''
            set -eu
            test "$(id -u)" = 1234
            test "$HOME" = /persist/operator
            test "$GH_CONFIG_DIR" = /persist/operator/.config/gh
            case "$1 $2" in
              "auth status") test -f "$GH_CONFIG_DIR/hosts.yml" ;;
              "auth login") umask 077; echo synthetic > "$GH_CONFIG_DIR/hosts.yml" ;;
              "auth setup-git") touch "$HOME/git-helper-configured" ;;
              *) exit 1 ;;
            esac
          ''
        );
      };
    };
  };
  testScript = ''
    start_all()
    host.wait_for_unit("multi-user.target")
    host.fail("service-enroll status")
    host.succeed("script -q -e -c 'service-enroll enroll github' /dev/null")
    host.fail("service-enroll status")
    host.succeed("printf 'n\\n' | script -q -e -c 'service-enroll enroll borg' /dev/null")
    host.succeed("service-enroll status; test -f /persist/operator/git-helper-configured")
    host.succeed("test $(stat -c %a /persist/borg/passphrase) = 600; test $(stat -c %a /persist/borg/append-only-key) = 600; test $(stat -c %a /persist/borg/maintenance-key) = 600")
    host.succeed("git config --file /persist/operator/.gitconfig --get credential.https://github.com.helper | grep -F /run/current-system/sw/bin/gh")
    host.succeed("test $(stat -c %u /persist/operator/.config/gh/hosts.yml) = 1234; test $(stat -c %a /persist/operator/.config/gh/hosts.yml) = 600")
    host.succeed("chmod 755 /persist/operator/.config/gh")
    host.fail("service-enroll status")
    host.succeed("chmod 700 /persist/operator/.config/gh; mount -t tmpfs wrong-source /persist/operator/.config/gh")
    host.fail("service-enroll status")
    host.succeed("umount /persist/operator/.config/gh; service-enroll status")
    host.succeed("mount -t tmpfs wrong-source /persist")
    host.fail("service-enroll list")
    host.succeed("umount /persist")
    machine.wait_for_unit("multi-user.target")
    machine.fail("systemctl start guarded-app.service")
    machine.succeed("mkdir -p /persist /persist-data")
    machine.succeed("mount -t tmpfs tmpfs /persist")
    machine.succeed("mount -t tmpfs tmpfs /persist-data")
    machine.succeed("printf '%s\\n' wrong > /persist/.incus-service-volume")
    machine.succeed("printf '%s\\n' test:guard-fixture:persist-data:guard-fixture-persist-data > /persist-data/.incus-service-volume")
    machine.fail("systemctl start guarded-app.service")
    machine.succeed("printf '%s\\n' test:guard-fixture:persist:guard-fixture-persist > /persist/.incus-service-volume")
    machine.succeed("systemctl start guarded-app.service")
    machine.succeed("test -f /run/guarded-app-started")
    machine.succeed("systemctl stop guarded-app.service")
    machine.succeed("umount /persist-data")
    machine.fail("systemctl start guarded-app.service")

    runtime.wait_for_unit("guest-api.service")
    runtime.succeed("mkdir -p /persist; mount -t tmpfs tmpfs /persist")
    runtime.fail("service-enroll identity")
    runtime.succeed("echo t3-work > /run/fixture-name; echo default > /run/fixture-project")
    runtime.fail("service-enroll identity")
    runtime.succeed("echo test > /run/fixture-project")
    runtime.succeed("mkdir -p /persist/var/lib/bootstrap; touch /persist/var/lib/bootstrap/existing")
    runtime.fail("service-enroll initialize")
    runtime.succeed("rm /persist/var/lib/bootstrap/existing; ln -s /tmp /persist/link")
    runtime.fail("service-enroll initialize")
    runtime.succeed("rm /persist/link; service-enroll initialize")
    runtime.fail("service-enroll initialize")
    runtime.succeed("rm /persist/.incus-service-volume")
    runtime.fail("systemctl start guarded-app")
    runtime.succeed("echo test:t3-other:persist:t3-other-persist > /persist/.incus-service-volume")
    runtime.fail("systemctl start guarded-app")
    runtime.succeed("echo test:t3-work:persist:t3-work-persist > /persist/.incus-service-volume")
    runtime.succeed("systemctl start guarded-app; test $(hostname) = t3-work")
    runtime.succeed("systemctl stop guarded-app; rm /run/guarded-app-started; echo t3-personal > /run/fixture-name")
    runtime.fail("systemctl start guarded-app")
    runtime.fail("test -e /run/guarded-app-started")
    runtime.succeed("echo prod > /run/fixture-project; echo prod:t3-personal:persist:t3-personal-persist > /persist/.incus-service-volume")
    runtime.succeed("systemctl start guarded-app; test $(hostname) = t3-personal")
    runtime.succeed("systemctl stop guarded-app; systemctl stop guest-api")
    runtime.fail("systemctl start guarded-app")
  '';
}
