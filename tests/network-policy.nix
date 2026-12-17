# Run guest isolation and Tailscale discovery tests against the generated firewall rules.
{ pkgs, ... }:
pkgs.testers.runNixOSTest {
  name = "host-network-policy";
  nodes.machine = { config, lib, ... }: {
    imports = [
      ../modules/nixos/networking/uplink.nix
      ../modules/nixos/networking/policy.nix
      ../modules/nixos/networking/incus.nix
    ];
    lab.network.localIPv6 = [ "2001:db8:1::/64" ];
    lab.network.guestBridges.incusha0 = {
      ipv4 = "10.78.0.1/24";
      ipv6 = "fd78:1ab0::1/64";
    };
    lab.network.guestIPv4TCPExceptions = [
      {
        bridge = "incusha0";
        address = "192.168.10.10";
        port = 7638;
      }
    ];
    networking.firewall = {
      interfaces.tailscale0.allowedTCPPorts = [
        22
        443
      ];
      allowedUDPPorts = [ 41641 ];
      checkReversePath = "loose";
    };
    environment.systemPackages = [
      pkgs.python3
      pkgs.iproute2
      pkgs.nftables
      pkgs.tailscale
      pkgs.headscale
      pkgs.openssl
    ];
    environment.etc."network-policy-test.nft".text = lib.concatStringsSep "\n" (
      lib.mapAttrsToList (_: table: ''
        table ${table.family} ${table.name} {
          ${table.content}
        }
      '') config.networking.nftables.tables
    );
    boot.kernelModules = [
      "nf_tables"
      "nf_conntrack"
      "nf_tables_bridge"
      "br_netfilter"
    ];
    virtualisation.memorySize = 2048;
  };
  testScript = ''
    machine.start()
    machine.wait_for_unit("multi-user.target")
    with subtest("networkd leaves Incus-style veth pairs unmanaged"):
        machine.wait_for_unit("systemd-networkd.service")
        machine.succeed("ip link add veth-host type veth peer name veth-guest")
        machine.succeed("udevadm settle")
        for link in ("veth-host", "veth-guest"):
            machine.wait_until_succeeds(f"networkctl list --no-legend --no-pager {link} | grep -w unmanaged", timeout=15)
        machine.succeed("ip link delete veth-host")
    for mode in (0, 1):
        prefix = f"TEST_BRIDGE_NETFILTER={mode} python3 "
        print(machine.succeed(prefix + "${./network-policy.py} /etc/network-policy-test.nft"))
        print(machine.succeed(prefix + "${./tailscale-discovery.py} /etc/network-policy-test.nft", timeout=180))
        print(machine.succeed(prefix + "${./tailscale-discovery.py} /etc/network-policy-test.nft ipv6", timeout=180))
  '';
}
