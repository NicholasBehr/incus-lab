{
  virtualisation.incus.preseed = {
    networks = [
      {
        name = "incusbr0";
        type = "bridge";
        config = {
          "ipv4.address" = "10.77.0.1/24";
          "ipv4.nat" = "true";
          "ipv6.address" = "fd77:1ab0::1/64";
          "ipv6.nat" = "true";
          "ipv6.dhcp.stateful" = "true";
          "dns.mode" = "none";
          "raw.dnsmasq" =
            "no-resolv\nserver=1.1.1.1\nserver=9.9.9.9\nserver=2606:4700:4700::1111\nserver=2620:fe::fe";
        };
      }
    ];
    projects =
      map
        (name: {
          inherit name;
          config = {
            "features.images" = "true";
            "features.profiles" = "true";
            "features.networks" = "false";
            "features.storage.volumes" = "true";
            restricted = "true";
            "restricted.networks.access" = "incusbr0";
            "restricted.devices.nic" = "managed";
            "restricted.devices.disk" = "managed";
            "restricted.containers.privilege" = "unprivileged";
            "restricted.containers.nesting" = "block";
            "restricted.virtual-machines.nesting" = "block";
          };
        })
        [
          "prod"
          "testing"
        ];
    profiles =
      map
        (project: {
          inherit project;
          name = "default";
          config."security.secureboot" = if project == "prod" then "true" else "false";
          devices = {
            eth0 = {
              type = "nic";
              name = "eth0";
              network = "incusbr0";
              "security.ipv4_filtering" = "true";
              "security.ipv6_filtering" = "true";
            };
            root = {
              type = "disk";
              path = "/";
              pool = "fast";
            };
          };
        })
        [
          "prod"
          "testing"
        ];
  };
  networking.firewall.interfaces.incusbr0 = {
    allowedTCPPorts = [ 53 ];
    allowedUDPPorts = [
      53
      67
      547
    ];
  };
  # Forwarding must not disable IPv6 router-advertisement learning upstream.
  boot.kernel.sysctl = {
    "net.ipv4.ip_forward" = 1;
    "net.ipv6.conf.all.forwarding" = 1;
  };
}
