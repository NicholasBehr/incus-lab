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
  testScript = ''
    start_all()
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
