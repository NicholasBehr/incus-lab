{ lib, ... }:
{
  options.lab.network = {
    guestBridges = lib.mkOption {
      default = { };
      description = "Managed guest bridges sharing the host's application isolation policy.";
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            ipv4 = lib.mkOption { type = lib.types.str; };
            ipv6 = lib.mkOption { type = lib.types.str; };
          };
        }
      );
    };
    allowGuestLanTransport = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Allow guests to reach LAN Tailscale peers on UDP 41641.";
    };
    guestIPv4TCPExceptions = lib.mkOption {
      default = [ ];
      description = "Exact outbound IPv4/TCP exceptions from dedicated managed guest bridges.";
      type = lib.types.listOf (
        lib.types.submodule {
          options = {
            bridge = lib.mkOption { type = lib.types.strMatching "[a-zA-Z0-9_-]{1,15}"; };
            address = lib.mkOption { type = lib.types.strMatching "([0-9]{1,3}\\.){3}[0-9]{1,3}"; };
            port = lib.mkOption { type = lib.types.port; };
          };
        }
      );
    };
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
}
