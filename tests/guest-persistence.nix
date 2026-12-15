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
    services.openssh = {
      enable = true;
      settings.PasswordAuthentication = false;
      hostKeys = [
        {
          path = "/etc/ssh/ssh_host_rsa_key";
          type = "rsa";
          bits = 3072;
        }
      ];
    };
    users.groups.borg = { };
    users.users.borg = {
      isSystemUser = true;
      group = "borg";
      home = "/var/lib/borg-test";
      createHome = true;
      shell = pkgs.bashInteractive;
    };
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
      "d /var/lib/borg-test/.ssh 0700 borg borg -"
    ];
    environment.etc."backup-guests-recovery.json".text = builtins.toJSON {
      identity = {
        project = "";
        service = config.networking.hostName;
        instance_type = "host";
        persistence_source = "enroll-fixture";
      };
      state_dir = "/persist/borg";
      binary = "${pkgs.openssh}/bin/ssh-keygen";
    };
    environment.systemPackages = [
      (pkgs.callPackage ../packages/backup-guests/package.nix { })
      pkgs.util-linux
      pkgs.borgbackup
      pkgs.openssh
    ];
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
    host.wait_for_unit("sshd.service")
    host.succeed("test ! -e /run/current-system/sw/bin/guest-state")
    for old in ("identity", "initialize", "prepare", "resume tailscale", "recovery borg"):
        host.fail("enroll-service " + old)

    host.fail("enroll-service status")
    host.succeed("script -q -e -c 'enroll-service enroll github' /dev/null")
    host.fail("enroll-service status")
    host.fail("printf 'n\\n\\n' | script -q -e -c 'enroll-service enroll borg' /dev/null")
    host.succeed("cp /persist/borg/append-only-key.pub /tmp/borg-first-key.pub")
    host.succeed("printf 'restrict,command=\"borg serve --append-only --restrict-to-path /var/lib/borg-test\" %s\\n' \"$(cat /persist/borg/append-only-key.pub)\" > /var/lib/borg-test/.ssh/authorized_keys; chown borg:borg /var/lib/borg-test/.ssh/authorized_keys; chmod 600 /var/lib/borg-test/.ssh/authorized_keys")
    fingerprint = host.succeed("ssh-keygen -lf /etc/ssh/ssh_host_rsa_key.pub | awk '{print $2}'").strip()
    host.succeed(f"printf 'n\\nready\\nssh://borg@127.0.0.1/./repo\\n{fingerprint}\\n' | script -q -e -c 'enroll-service enroll borg' /dev/null")
    host.succeed("cmp /tmp/borg-first-key.pub /persist/borg/append-only-key.pub")
    host.succeed("enroll-service status")
    host.fail("backup-guests recovery-export")
    host.succeed("script -q -e -c 'backup-guests recovery-export' /tmp/borg-recovery >/dev/null; grep -q 'Repository ID:' /tmp/borg-recovery")
    host.succeed("test -f /persist/operator/git-helper-configured")
    host.succeed("test $(stat -c %a /persist/borg/passphrase) = 600; test $(stat -c %a /persist/borg/append-only-key) = 600; test ! -e /persist/borg/maintenance-key")
    host.succeed("git config --file /persist/operator/.gitconfig --get credential.https://github.com.helper | grep -F /run/current-system/sw/bin/gh")
    host.succeed("test $(stat -c %u /persist/operator/.config/gh/hosts.yml) = 1234; test $(stat -c %a /persist/operator/.config/gh/hosts.yml) = 600")
    host.succeed("chmod 755 /persist/operator/.config/gh")
    host.fail("enroll-service status")
    host.succeed("chmod 700 /persist/operator/.config/gh; mount -t tmpfs wrong-source /persist/operator/.config/gh")
    host.fail("enroll-service status")
    host.succeed("umount /persist/operator/.config/gh; enroll-service status github")
    host.succeed("mount -t tmpfs wrong-source /persist")
    host.fail("enroll-service list")
    host.succeed("umount /persist")
    machine.wait_for_unit("multi-user.target")
    machine.fail("systemctl start guarded-app.service")
    machine.succeed("mkdir -p /persist /persist-data")
    machine.succeed("mount -t tmpfs tmpfs /persist")
    machine.succeed("mount -t tmpfs tmpfs /persist-data; touch /persist-data/existing")
    machine.fail("guest-state prepare --initialize")
    machine.succeed("test ! -e /persist/.incus-service-volume; rm /persist-data/existing")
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
    runtime.fail("guest-state identity")
    runtime.succeed("echo t3-work > /run/fixture-name; echo default > /run/fixture-project")
    runtime.fail("guest-state identity")
    runtime.succeed("echo test > /run/fixture-project")
    runtime.succeed("mkdir -p /persist/var/lib/bootstrap; touch /persist/var/lib/bootstrap/existing")
    runtime.fail("guest-state prepare --initialize")
    runtime.succeed("rm /persist/var/lib/bootstrap/existing; ln -s /tmp /persist/link")
    runtime.fail("guest-state prepare --initialize")
    runtime.fail("guest-state prepare")
    runtime.fail("guest-state status")
    runtime.succeed("test ! -e /persist/.incus-service-volume")
    runtime.succeed("rm /persist/link; guest-state prepare --initialize")
    runtime.fail("guest-state prepare --initialize")
    runtime.succeed("guest-state status; test ! -e /run/current-system/sw/bin/enroll-service")
    runtime.succeed("hostname incorrect")
    runtime.fail("guest-state status")
    runtime.succeed("test $(hostname) = incorrect; guest-state prepare")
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
