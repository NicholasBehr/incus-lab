# Run the Incus certificate and API integration test in a NixOS VM.
{ pkgs, ... }:
pkgs.testers.runNixOSTest {
  name = "incus-management";
  nodes.machine = {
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
    print(machine.succeed("python3 ${./incus-management.py} ${../modules/nixos/scripts/incus-tailscale.sh}"))
  '';
}
