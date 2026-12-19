# Run the Incus certificate and API integration test in a NixOS VM.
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
    virtualisation.incus = {
      enable = true;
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
    with subtest("both service projects admit explicit GPU devices after preseed"):
        gpu = "incus profile device add media intel gpu gputype=physical vendorid=8086 gid=303 mode=0660"
        for project in ("test", "prod"):
            machine.succeed(f"incus profile create media --project {project}")
            machine.succeed(f"incus project set {project} restricted.devices.gpu=block")
            assert "GPU devices are forbidden" in machine.fail(f"{gpu} --project {project} 2>&1")
        machine.succeed("systemctl restart incus-preseed.service")
        for project in ("test", "prod"):
            machine.succeed(f"{gpu} --project {project}")
            profile = json.loads(machine.succeed(f"incus query /1.0/profiles/default?project={project}"))
            assert all(d["type"] != "gpu" for d in profile["devices"].values())
            machine.fail(f"incus profile device add media raw unix-char source=/dev/null --project {project}")
    with subtest("preseed migrates an existing bridge to direct guest DNS"):
        machine.succeed("incus network set incusbr0 raw.dnsmasq=no-resolv")
        machine.succeed("systemctl restart incus-preseed.service")
        assert not machine.succeed("incus network get incusbr0 raw.dnsmasq").strip()
        servers = machine.succeed("incus network get incusbr0 dns.nameservers").strip()
        assert servers == "1.1.1.1,9.9.9.9,2606:4700:4700::1111,2620:fe::fe", servers
    print(machine.succeed("python3 ${./incus-management.py} ${../modules/nixos/scripts/incus-tailscale.sh}"))
  '';
}
