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
  '';
}
