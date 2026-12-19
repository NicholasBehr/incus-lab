# Host network boundary

The host uses either available uplink address family. IPv4 DHCP and IPv6 router
advertisements/DHCP are supported; neither family is individually required.
`hosts/incus-lab/network.nix` lists local application-denied prefixes. The current
inventory is `192.168.0.0/16` with no IPv6 LAN. Add all routed local ranges,
including public IPv4 and global IPv6 LAN prefixes, before using them. Private
IPv4, CGNAT, ULA, link-local and multicast destinations are blocked for ordinary
application egress without needing extra inventory entries.

Ordinary host and guest applications may reach the public Internet and receive
replies. New application connections to the host, LAN or other guests must use
Tailscale, except for the dedicated Home Assistant radio connection described
below. Each guest enrolls independently; the host neither advertises routes
nor forwards decrypted tailnet traffic. Both bridges provide DHCP and advertise
the [public DNS servers](../modules/nixos/networking/public-dns.nix) directly
over DHCP and IPv6 router advertisements. The host ignores LAN-supplied DNS.
Neighbor discovery and essential ICMP remain available. mDNS and
LLMNR are disabled in the host resolver. Multicast discovery does not grant a
route around the LAN or bridge application restrictions.

## Bridge DNS migration and checks

Preseed explicitly clears `raw.dnsmasq` on existing bridges so Incus can apply
its AppArmor profile. Guests query the public resolvers directly. The firewall
blocks guest TCP and UDP queries to host port 53 to keep the host's Tailscale
DNS view private. Check for static bridge DNS addresses before the update.
During the planned maintenance window, renew old leases or start guests after
`incus-preseed.service` completes. Guests still using the bridge address for DNS
will need fresh resolver settings.

On the host, verify both networks and running dnsmasq profiles after preseed.

```sh
for bridge in incusbr0 incusha0; do
  sudo incus network get "$bridge" raw.dnsmasq --project default
  sudo incus network get "$bridge" dns.nameservers --project default
done
sudo sh -c 'for pid in $(pgrep -x dnsmasq); do cat /proc/$pid/attr/current; done'
sudo journalctl -b -u incus.service -u incus-preseed.service
```

Expect an empty override, the four public resolver addresses and an enforcing
dnsmasq profile for each bridge. Verify a fresh lease and public name resolution
on each network. A DHCP bind error confined to teardown needs no change if the
next startup binds both sockets and guests obtain leases. Investigate errors
that recur while running or leave a bridge without DHCP.

## Tailscale transport exception

Host tailscaled marks its transport sockets with its Linux bypass mark; those
packets may reach direct LAN peers. This exception is not a global allowance for
host applications to use UDP on the LAN. Privileged host processes are trusted
and can change the firewall or packet marks.

Guests have an explicit UDP destination port 41641 exception to local peers.
Same-bridge direct transport uses source and destination port 41641. Configure
guest Tailscale to use that port. A peer using another port may fall back to a
relay; this policy does not promise a direct path for arbitrary port mappings.
The host cannot authenticate a guest's encrypted traffic: an application in a
guest can also use this UDP exception. Enforcement that the port actually belongs
to tailscaled requires guest policy, which is outside this host-only scope.

## Incus controls

`incusbr0` provides NAT for `10.77.0.0/24` and `fd77:1ab0::/64`. Home Assistant's
exclusive production bridge `incusha0` provides `10.78.0.0/24` and
`fd78:1ab0::/64` under the same isolation rules. Only that bridge has an exact
IPv4/TCP exception to the SLZB radio, initially `192.168.1.2:7638`; the host and
ordinary guests remain denied. Configure it in `guests/home-assistant/network.nix`
and reserve this bridge for Home Assistant. IPv6 guest
addresses exist even without upstream IPv6, but that does not provide IPv6 WAN
connectivity. The host inet firewall controls routing; a separate bridge-family
filter blocks direct application traffic between ports, even when bridged traffic
does not traverse the IP forwarding hook. Incus retains its own NAT and anti-spoof
rules. Firewall reloads replace only our tables, never flush Incus tables.

The `prod` project permits managed NICs on `incusbr0` and `incusha0`; `test`
permits only `incusbr0`. Both require managed disks. Privileged containers and low-level configuration are
restricted by project policy. Default profiles enable MAC/IP anti-spoof filtering.
Use project-restricted client credentials; an unrestricted Incus administrator
can change host networking and is effectively a host administrator. Do not attach
physical/macvlan NICs or use the unrestricted default project for workloads.
Preseed updates create/update declared entities but do not remove old networks,
profiles or devices: reconcile existing Incus state before deployment.

Prod profiles default to Secure Boot enabled; `test` defaults to disabled for
ephemeral test images. These are profile defaults, not an immutable enforcement
mechanism or certificate enrollment. Prod firmware trust still needs the intended
Prod public certificate. The host's own Secure Boot is independent.

## Acceptance

`checks.x86_64-linux.network-policy` runs the generated host/bridge rules inside
an isolated NixOS VM, with synthetic LAN, WAN, tailnet interface and two guests.
It tests both address families, including a missing IPv4 or IPv6 default route,
with bridge-netfilter both enabled and disabled. The inet forwarding policy
explicitly preserves same-bridge IPv6 neighbor solicitation/advertisement when
bridge-netfilter sends those packets through both firewall families.
The synthetic tailnet interface tests firewall boundaries. A separate test runs
real Tailscale daemons for the host, two guests and a LAN peer against a temporary
local Headscale control server. It checks direct encrypted connections on IPv4-only
and IPv6-only underlays, without production credentials. mDNS tests cover unicast
port 5353 and IPv4/IPv6 multicast on the uplink and between bridge ports.

`checks.x86_64-linux.incus-management` tests the real Incus API: untrusted versus
trusted clients, live certificate rotation, failed issuance, and invalid replacement.
Issuance and Serve commands are stubbed in this test; external Tailscale HTTPS
issuance and the actual tailnet access policy still require connected acceptance.

On the real tailnet, also test authorized/unauthorized SSH and Incus clients,
MagicDNS/HTTPS issuance, certificate renewal failures, console WebSockets and
Tailscale direct-path/relay behavior. Application port exposure belongs to each
node; the tailnet grants independently restrict which identities may reach it.
