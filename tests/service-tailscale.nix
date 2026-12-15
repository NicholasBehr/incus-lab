{ pkgs }:
let
  provider = pkgs.writeScriptBin "tailscale" ''
    #!${pkgs.python3}/bin/python3
    import json, pathlib, sys
    root = pathlib.Path('/persist/tailscale')
    state = root / 'provider.json'
    args = sys.argv[1:]
    if args[:1] == ['status']:
        print(state.read_text() if state.exists() else json.dumps({'BackendState':'NeedsLogin','HaveNodeKey':False}))
    elif args[:1] == ['up']:
        with (root / 'up.log').open('a') as log:
            log.write(json.dumps(args) + '\n')
        hostname = next(a.split('=',1)[1] for a in args if a.startswith('--hostname='))
        state.write_text(json.dumps({'BackendState':'Running','HaveNodeKey':True,
            'Self':{'Online':True,'DNSName':hostname+'.fixture.ts.net.','Tags':['tag:fixture']}}))
    elif args[:1] == ['serve']:
        with (root / 'serve.log').open('a') as log:
            log.write(json.dumps(args)+'\n')
    else:
        raise SystemExit(1)
  '';
  node = guest: { config, lib, ... }: {
    imports = [
      ../modules/nixos/guest-persistence.nix
      ../modules/nixos/service-tailscale.nix
    ];
    networking.hostName = if guest then "guest-fixture" else "host-fixture";
    virtualisation.fileSystems."/persist" = {
      device = "tailscale-fixture";
      fsType = "tmpfs";
      neededForBoot = true;
    };
    services.incusGuestPersistence = lib.mkIf guest {
      enable = true;
      project = "test";
      name = "guest-fixture";
      instanceType = "container";
      guardedServices = [ "fixture-app" ];
    };
    services.serviceEnrollment = {
      instanceType = if guest then "container" else "host";
      project = if guest then "test" else null;
      service = config.networking.hostName;
      # Missing unrelated enrollment must not block the Tailscale endpoint.
      credentials.github = {
        kind = "github";
        binary = "${pkgs.coreutils}/bin/false";
        stateDir = "/persist/operator";
        uid = 1234;
        gid = 100;
        home = "/persist/operator";
      };
    };
    services.serviceTailscale = {
      enable = true;
      tag = "tag:fixture";
      stateDirectory = "/persist/tailscale";
      serve = {
        "/" = "http://127.0.0.1:8000";
        "/office" = "http://127.0.0.1:9980";
      };
      tcpForwards."8443" = "tcp://127.0.0.1:9000";
      upstreamServices = [ "fixture-app.service" ];
    };
    services.tailscale.package = lib.mkForce provider;
    systemd.services.tailscaled.serviceConfig = {
      Type = "simple";
      ExecStart = "${pkgs.writeShellScript "synthetic-tailscaled" ''
        test -e /persist/tailscale/tailscaled.state || printf synthetic-node-key > /persist/tailscale/tailscaled.state
        exec ${pkgs.coreutils}/bin/sleep infinity
      ''}";
    };
    systemd.services.fixture-app = {
      serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
    };
  };
in
pkgs.testers.runNixOSTest {
  name = "service-tailscale";
  nodes.host = node false;
  nodes.guest = node true;
  testScript = ''
    start_all()
    host.wait_for_unit("tailscaled.service")
    guest.wait_for_unit("multi-user.target")
    host.succeed("test ! -e /run/current-system/sw/bin/guest-state")
    guest.fail("systemctl start tailscaled")
    guest.succeed("test ! -e /persist/.incus-service-volume; test ! -e /persist/tailscale/tailscaled.state")
    guest.succeed("guest-state prepare --initialize; systemctl reset-failed; systemctl start tailscaled")
    guest.wait_for_unit("tailscaled.service")

    for machine in (host, guest):
        # Pending login and device approval must never trigger background up.
        machine.fail("systemctl restart service-tailscale-activate")
        machine.succeed("test ! -e /persist/tailscale/up.log")
        machine.succeed("echo '{\"HaveNodeKey\":true,\"BackendState\":\"NeedsMachineAuth\"}' > /persist/tailscale/provider.json")
        machine.fail("systemctl restart service-tailscale-activate")
        machine.succeed("test ! -e /persist/tailscale/up.log")
        machine.succeed("echo '{\"HaveNodeKey\":true,\"BackendState\":\"Stopped\"}' > /persist/tailscale/provider.json")
        machine.succeed("systemctl restart service-tailscale-activate; systemctl restart service-tailscale-serve")
        machine.succeed("enroll-service status tailscale")
        machine.fail("enroll-service status")
        machine.succeed("grep -q -- '--set-path=/office' /persist/tailscale/serve.log; grep -q -- '--tcp=8443' /persist/tailscale/serve.log")
        machine.succeed("grep -q -- '--accept-routes=false' /persist/tailscale/up.log")
        machine.succeed("cp /persist/tailscale/tailscaled.state /tmp/identity-before; systemctl restart tailscaled")
        machine.wait_for_unit("service-tailscale-serve.service")
        machine.succeed("cmp /tmp/identity-before /persist/tailscale/tailscaled.state")
        # A fresh enrollment check gates Serve even after previous success.
        machine.succeed("systemctl stop service-tailscale-serve; echo '{\"HaveNodeKey\":true,\"BackendState\":\"NeedsLogin\"}' > /persist/tailscale/provider.json")
        machine.fail("systemctl start service-tailscale-serve")

    guest.succeed("echo test:foreign:persist:foreign-persist > /persist/.incus-service-volume")
    guest.fail("guest-state status")
    guest.fail("systemctl restart fixture-app")
    guest.fail("systemctl restart tailscaled")
  '';
}
