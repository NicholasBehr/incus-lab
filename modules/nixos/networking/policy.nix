# Generate nftables rules for the host boundary and guest network isolation.
{ config, lib, ... }:
let
  cfg = config.lab.network;
  addresses = xs: lib.concatStringsSep ", " xs;
  bridges = addresses (map (s: ''"${s}"'') (builtins.attrNames cfg.guestBridges));
in
{
  imports = [ ./options.nix ];

  config = {
    assertions = map (exception: {
      assertion = builtins.hasAttr exception.bridge cfg.guestBridges;
      message = "A guest TCP exception must name a declared managed bridge.";
    }) cfg.guestIPv4TCPExceptions;
    networking = {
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
              # Prevent dnsmasq from forwarding guest queries through host split DNS.
              iifname { ${bridges} } meta l4proto { tcp, udp } th dport 53 counter drop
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
              oifname { ${bridges} } udp sport { 67, 547 } accept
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
              ${lib.concatMapStringsSep "\n" (bridge: ''
                iifname "${bridge}" oifname "${bridge}" meta l4proto ipv6-icmp icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } accept
              '') (builtins.attrNames cfg.guestBridges)}
              iifname { ${bridges} } ${
                lib.optionalString (!cfg.allowGuestLanTransport) "oifname { ${bridges} } "
              }udp dport 41641 accept
              ${lib.concatMapStringsSep "\n" (exception: ''
                iifname "${exception.bridge}" oifname != { ${bridges} } ip daddr ${exception.address} tcp dport ${toString exception.port} counter accept
              '') cfg.guestIPv4TCPExceptions}
              iifname { ${bridges} } jump destination
              iifname { ${bridges} } oifname != { ${bridges} } accept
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
              meta ibrname { ${bridges} } ether type arp accept
              meta ibrname { ${bridges} } meta l4proto ipv6-icmp icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } accept
              meta ibrname { ${bridges} } udp sport 41641 udp dport 41641 accept
              meta ibrname { ${bridges} } counter drop
            }
          '';
        };
      };
      firewall.extraForwardRules = ''
        iifname { ${bridges} } accept
      '';
    };
  };
}
