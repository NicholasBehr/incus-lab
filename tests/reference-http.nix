{ pkgs }:
pkgs.testers.runNixOSTest {
  name = "reference-http";
  nodes.machine =
    { lib, pkgs, ... }:
    {
      imports = [
        (import ../examples/reference-service.nix {
          name = "reference-container";
          instanceType = "container";
        })
      ];
      services.serviceTailscale.enable = lib.mkForce false;
      environment.systemPackages = [ pkgs.curl ];
    };
  testScript = ''
    start_all()
    machine.wait_for_unit("multi-user.target")
    machine.fail("systemctl start reference-http.service")
    machine.succeed("mkdir -p /persist")
    machine.succeed("mount -t tmpfs tmpfs /persist")
    machine.succeed("mkdir -p /persist/state")
    machine.succeed("printf '%s\\n' test:reference-container:persist:reference-container-persist > /persist/.incus-service-volume")
    machine.succeed("printf '%s\\n' reference-ok > /persist/state/index.html")
    machine.succeed("systemctl start reference-http.service")
    machine.wait_for_unit("reference-http.service")
    machine.wait_until_succeeds("curl --fail --silent --max-time 2 http://127.0.0.1:8080/ | grep -q reference-ok")
    machine.fail("curl --fail --silent --max-time 2 http://$(hostname -I | awk '{print $1}'):8080/")
  '';
}
