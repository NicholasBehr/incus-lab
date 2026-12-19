# Run the Incus project policy, certificate and API tests in a NixOS VM.
{ pkgs, ... }:
let
  # Exercise the host's real project restrictions with disposable directory pools.
  host = import ../hosts/incus-lab/incus.nix {
    inherit (pkgs) lib;
    config.lab.network.guestBridges = { };
  };
in
pkgs.testers.runNixOSTest {
  name = "incus-management";
  nodes.machine = {
    imports = [ ../modules/nixos/networking/incus.nix ];
    # Give the test host a software DRM device without GPU passthrough.
    boot.kernelModules = [ "vgem" ];
    virtualisation.incus = {
      enable = true;
      package = pkgs.callPackage ../modules/nixos/incus-package.nix { };
      preseed = {
        inherit (host.virtualisation.incus.preseed) projects profiles;
        config."core.https_address" = "127.0.0.1:8443";
        storage_pools = map (pool: {
          inherit (pool) name;
          driver = "dir";
        }) host.virtualisation.incus.preseed.storage_pools;
      };
    };
    networking.nftables.enable = true;
    # This test covers the API and certificate integration. AppArmor first-boot
    # behavior is covered by the installed-host acceptance procedure.
    security.apparmor.enable = false;
    environment.systemPackages = [
      pkgs.python3
      pkgs.openssl
      pkgs.jq
      pkgs.curl
    ];
    virtualisation.memorySize = 1024;
  };
  testScript = ''
    import json

    machine.start()
    machine.wait_for_unit("incus-preseed.service")
    node = "/dev/dri/renderD128"
    render = f"unix-char source={node} path={node} gid=303 mode=0660"
    gpu = "gpu gputype=physical vendorid=8086"
    projects = ("test", "prod")

    with subtest("preseed upgrades existing restricted projects"):
        machine.succeed(f"test -c {node}")
        for project in projects:
            cli = f"incus --project {project}"
            machine.succeed(f"{cli} profile create media")
            machine.succeed(f"{cli} project set {project} restricted.devices.unix-char=block")
            error = machine.fail(f"{cli} profile device add media render {render} 2>&1")
            assert "Unix character devices are forbidden" in error, error
        machine.succeed("systemctl restart incus-preseed.service")

    for project in projects:
        cli = f"incus --project {project}"
        with subtest(f"{project} accepts only the exact render mapping"):
            profile = json.loads(machine.succeed(f"incus query /1.0/profiles/default?project={project}"))
            assert not any(d["type"] in ("gpu", "unix-char", "pci") for d in profile["devices"].values())
            machine.succeed(f"{cli} profile device add media render {render}")
            for invalid in (
                render.replace(node, "/dev/dri/card0"),
                render.replace(node, "/dev/dri/renderD129"),
                render.replace(f"source={node}", "source=/dev/null"),
                render.replace(f"path={node}", "path=/dev/other"),
                render.replace("gid=303", "gid=0"),
                render.replace("0660", "0666"),
                render + " major=1 minor=3",
                render + " required=false",
            ):
                error = machine.fail(f"{cli} profile device add media other {invalid} 2>&1")
                assert "Only the canonical DRM render node mapping is allowed" in error, error
            machine.succeed(f"{cli} init --empty --vm vm -d root,size=1GiB")
            error = machine.fail(f"{cli} config device add vm render {render} 2>&1")
            assert "Unsupported device type" in error, error
            for target in ("profile device add media", "config device add vm"):
                error = machine.fail(f"{cli} {target} intel {gpu} 2>&1")
                assert "GPU devices are forbidden" in error, error
                error = machine.fail(f"{cli} {target} pci pci address=0000:00:02.0 2>&1")
                assert "PCI devices are forbidden" in error, error

        with subtest(f"{project} unprivileged container can open only the render node"):
            machine.succeed(f"{cli} init --empty probe -d root,size=1GiB -c limits.memory=128MiB -c limits.cpu=1")
            machine.succeed(f"{cli} config device add probe render {render}")
            error = machine.fail(f"{cli} config device set probe render mode=0666 2>&1")
            assert "Only the canonical DRM render node mapping is allowed" in error, error
            machine.succeed(f"{cli} config device remove probe render")
            machine.succeed(f"{cli} profile add probe media")
            busybox = "${pkgs.pkgsStatic.busybox}/bin/busybox"
            for path in ("sbin/init", "bin/busybox"):
                machine.succeed(f"{cli} file push -p --mode=0755 {busybox} probe/{path}")
            machine.succeed(f"{cli} start probe")
            user = f"{cli} exec probe --cwd / --user 1000"
            run = f"{user} --group 303 -- /bin/busybox"
            assert machine.succeed(f"{run} stat -c '%u:%g:%a:%t:%T' {node}").strip() == "0:303:660:e2:80"
            machine.succeed(f"{run} sh -c 'test /dev/dri/* = {node} && exec 3<>{node}'")
            error = machine.fail(f"{user} --group 1000 -- /bin/busybox sh -c 'exec 3<>{node}' 2>&1")
            assert "Permission denied" in error, error
            machine.succeed(f"{cli} stop probe --force")

    with subtest("preseed migrates an existing bridge to direct guest DNS"):
        machine.succeed("incus network set incusbr0 raw.dnsmasq=no-resolv")
        machine.succeed("systemctl restart incus-preseed.service")
        assert not machine.succeed("incus network get incusbr0 raw.dnsmasq").strip()
        servers = machine.succeed("incus network get incusbr0 dns.nameservers").strip()
        assert servers == "1.1.1.1,9.9.9.9,2606:4700:4700::1111,2620:fe::fe", servers
    print(machine.succeed("python3 ${./incus-management.py} ${../modules/nixos/scripts/incus-tailscale.sh}"))
  '';
}
