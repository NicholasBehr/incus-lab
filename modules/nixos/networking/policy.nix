# Generate nftables rules for the host boundary and guest network isolation.
{ config, lib, ... }:
let
  cfg = config.lab.network;
  addresses = xs: lib.concatStringsSep ", " xs;
in
{
  options.lab.network = {
    localIPv4 = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Additional local/routed IPv4 prefixes, including public LAN ranges. Never include the default route.";
    };
    localIPv6 = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Local/routed global IPv6 prefixes. ULA and link-local are already blocked for applications.";
    };
  };

  config.networking = {
    nftables.tables = {
      lab-boundary = {
        family = "inet";
        content = ''
          set local4 {
            type ipv4_addr; flags interval; auto-merge;
            elements = { ${
              addresses (
                [
                  "0.0.0.0/8"
                  "10.0.0.0/8"
                  "100.64.0.0/10"
                  "127.0.0.0/8"
                  "169.254.0.0/16"
                  "172.16.0.0/12"
                  "192.168.0.0/16"
                  "224.0.0.0/3"
                ]
                ++ cfg.localIPv4
              )
            } }
          }
          ${lib.optionalString (cfg.localIPv6 != [ ]) ''
            set local6 {
              type ipv6_addr; flags interval; auto-merge;
              elements = { ${addresses cfg.localIPv6} }
            }
          ''}
          chain destination {
            ip daddr @local4 counter drop
            ip6 daddr != 2000::/3 counter drop
            ${lib.optionalString (cfg.localIPv6 != [ ]) "ip6 daddr @local6 counter drop"}
          }
          chain input {
            type filter hook input priority filter - 10; policy accept;
            iifname { "lo", "tailscale0" } accept
            ct state { established, related } accept
            meta l4proto ipv6-icmp icmpv6 type { destination-unreachable, packet-too-big, time-exceeded, parameter-problem, nd-router-advert, nd-router-solicit, nd-neighbor-solicit, nd-neighbor-advert, mld-listener-query, mld-listener-report, mld-listener-done, mld2-listener-report } accept
            meta l4proto ipv6-icmp drop
            ip protocol icmp icmp type echo-request drop
          }
          chain output {
            type filter hook output priority filter - 10; policy accept;
            oifname { "lo", "tailscale0" } accept
            ct state invalid drop
            ct state { established, related } accept
            # tailscaled marks its own transport; applications cannot set this
            # without privileges. This also permits direct peers on the LAN.
            meta mark & 0xff0000 == 0x80000 accept
            udp sport 68 udp dport 67 accept
            udp sport 546 udp dport 547 accept
            meta l4proto ipv6-icmp icmpv6 type { nd-router-solicit, nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert, mld-listener-query, mld-listener-report, mld-listener-done, mld2-listener-report } accept
            oifname "incusbr0" udp sport { 53, 67, 547 } accept
            jump destination
          }
          chain forward {
            type filter hook forward priority filter - 10; policy drop;
            ct state invalid drop
            # Permit transport to/from guests, but never route decrypted tailnet
            # traffic for them. Each guest enrolls its own Tailscale identity.
            iifname "tailscale0" drop
            oifname "tailscale0" drop
            ct state { established, related } accept
            # br_netfilter can also send same-bridge neighbor discovery through
            # this hook. Preserve only NS/NA here; application isolation still
            # applies in both the inet and bridge tables.
            iifname "incusbr0" oifname "incusbr0" meta l4proto ipv6-icmp icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } accept
            iifname "incusbr0" udp dport 41641 accept
            iifname "incusbr0" jump destination
            iifname "incusbr0" oifname != "incusbr0" accept
          }
        '';
      };
      # Same-bridge traffic need not traverse the inet forward hook. Preserve
      # neighbor discovery and the explicit transport exception, not application
      # access between guests. Do not depend on bridge-netfilter sysctls.
      lab-bridge = {
        family = "bridge";
        content = ''
          chain forward {
            type filter hook forward priority filter - 10; policy accept;
            meta ibrname "incusbr0" ether type arp accept
            meta ibrname "incusbr0" meta l4proto ipv6-icmp icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } accept
            meta ibrname "incusbr0" udp sport 41641 udp dport 41641 accept
            meta ibrname "incusbr0" counter drop
          }
        '';
      };
    };
    firewall.extraForwardRules = ''
      iifname "incusbr0" accept
    '';
  };
}
