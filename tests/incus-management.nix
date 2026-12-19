# Run the Incus certificate and API integration test in a NixOS VM.
{ pkgs, ... }:
pkgs.testers.runNixOSTest {
  name = "incus-management";
  nodes.machine = {
    imports = [ ../modules/nixos/networking/incus.nix ];
    virtualisation.incus = {
      enable = true;
      preseed.config."core.https_address" = "127.0.0.1:8443";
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
    machine.start()
    machine.wait_for_unit("incus-preseed.service")
    with subtest("preseed migrates an existing bridge to direct guest DNS"):
        machine.succeed("incus network set incusbr0 raw.dnsmasq=no-resolv")
        machine.succeed("systemctl restart incus-preseed.service")
        assert not machine.succeed("incus network get incusbr0 raw.dnsmasq").strip()
        servers = machine.succeed("incus network get incusbr0 dns.nameservers").strip()
        assert servers == "1.1.1.1,9.9.9.9,2606:4700:4700::1111,2620:fe::fe", servers
    print(machine.succeed("python3 ${./incus-management.py} ${../modules/nixos/scripts/incus-tailscale.sh}"))
  '';
}
