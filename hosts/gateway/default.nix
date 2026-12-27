{ pkgs, ... }:
{
  imports = [
    ./platform.nix
    ./disk.nix
  ];
  environment.etc."gateway-version".source = ./VERSION;
  boot.supportedFilesystems = [
    "squashfs"
    "overlay"
  ];
  networking.hostName = ""; # The installer persists the chosen name in /etc/hostname.
  users.users.root.hashedPasswordFile = "/var/lib/gateway/console.hash";

  services.tailscale = {
    enable = true;
    openFirewall = true;
    useRoutingFeatures = "server";
    extraSetFlags = [
      "--advertise-exit-node"
      "--accept-dns=false"
    ];
  };
  # Preserve IPv6 router advertisements when forwarding is enabled.
  boot.kernel.sysctl."net.ipv6.conf.default.accept_ra" = 2;
  networking.useNetworkd = true;
  # No local console or control-plane startup dependency on a DHCP lease.
  systemd.network.wait-online.enable = false;
  services.resolved.settings.Resolve.LLMNR = false;
  systemd.services.tailscaled = {
    requires = [ "nftables.service" ];
    after = [ "nftables.service" ];
  };
  networking.useDHCP = false;
  # The installer persists a MAC-matched networkd file with link group 42.
  networking.firewall.enable = true;
  networking.nftables.enable = true;

  # Tailscale supplies masquerading and tailnet policy. Limit forwarding
  # independently of its rules, including before enrollment and on logout.
  networking.nftables.tables.gateway = {
    family = "inet";
    content = ''
      chain forward {
        type filter hook forward priority -10; policy drop;
        ct state invalid drop
        iifname "tailscale0" oifname "tailscale0" drop
        iifname "tailscale0" ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/3 } drop
        iifname "tailscale0" ip6 daddr != 2000::/3 drop
        iifname "tailscale0" meta oifgroup 42 accept
        oifname "tailscale0" ct state established,related accept
      }
    '';
  };
  # Match the installer's MAC even before networkd assigns link group 42.
  # Keep offload tuning independent of link setup on unsupported drivers.
  services.udev.extraRules = ''
    ACTION=="add", SUBSYSTEM=="net", ATTR{type}=="1", PROGRAM=="${pkgs.gnugrep}/bin/grep -Fxiq MACAddress=$attr{address} /etc/systemd/network/10-gateway.network", RUN+="${pkgs.ethtool}/bin/ethtool -K $name rx-udp-gro-forwarding on rx-gro-list off"
  '';
  environment.systemPackages = [
    pkgs.ethtool
    pkgs.iperf3
  ];
}
