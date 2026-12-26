use super::*;
use std::net::IpAddr;

pub const FILE: &str = "/etc/systemd/network/10-gateway.network";

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut words = line.split_whitespace();
    words.find(|w| *w == key)?;
    words.next()
}

fn route<'a>(routes: &'a str, nic: &str) -> Result<Option<&'a str>> {
    let mut matches = routes.lines().filter(|r| field(r, "dev") == Some(nic));
    let first = matches.next();
    check(
        matches.next().is_none() && !first.is_some_and(|r| r.contains("nexthop")),
        "ambiguous default routes",
    )?;
    Ok(first)
}

fn reachable(addr: IpAddr, prefix: u8, via: IpAddr) -> bool {
    if via == addr || via.is_unspecified() || via.is_multicast() || via.is_loopback() {
        return false;
    }
    match (addr, via) {
        (IpAddr::V4(a), IpAddr::V4(b)) if (1..=32).contains(&prefix) => {
            (a.to_bits() ^ b.to_bits()) >> (32 - prefix) == 0
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if (1..=128).contains(&prefix) => {
            b.is_unicast_link_local() || (a.to_bits() ^ b.to_bits()) >> (128 - prefix) == 0
        }
        _ => false,
    }
}

// Never turn a leased address into a permanent assignment.
fn family(route: Option<&str>, addresses: &str, v6: bool) -> Result<String> {
    let mut lines = addresses.lines();
    let first = lines.next();
    let Some(route) = route else {
        check(v6 && first.is_none(), "missing default route")?;
        return Ok("IPv6AcceptRA=yes\n".into());
    };
    let proto = field(route, "proto");
    let dynamic = |line: &str| {
        line.split_whitespace()
            .any(|w| w == "dynamic" || w == "temporary")
    };
    let first = first.ok_or("missing global uplink address")?;
    if matches!((v6, proto), (false, Some("dhcp")) | (true, Some("ra"))) {
        check(
            addresses.lines().all(dynamic),
            "mixed static and dynamic addresses",
        )?;
        return Ok(if v6 {
            "IPv6AcceptRA=yes\n"
        } else {
            "DHCP=ipv4\n"
        }
        .into());
    }
    check(
        proto == Some("static")
            && !dynamic(first)
            && lines.next().is_none()
            && !first.contains("deprecated")
            && !first.contains("tentative")
            && !first.contains("dadfailed"),
        "expected a single static address and static route, DHCPv4 or IPv6 RA",
    )?;
    let (addr, prefix) = field(first, if v6 { "inet6" } else { "inet" })
        .and_then(|a| a.split_once('/'))
        .ok_or("missing address prefix")?;
    let addr: IpAddr = addr.parse()?;
    let prefix: u8 = prefix.parse()?;
    let gateway: IpAddr = field(route, "via").ok_or("missing gateway")?.parse()?;
    check(
        addr.is_ipv6() == v6
            && reachable(addr, prefix, gateway)
            && !route.split_whitespace().any(|w| w == "onlink"),
        "unsupported static route",
    )?;
    let mode = if v6 { "IPv6AcceptRA=no" } else { "DHCP=no" };
    Ok(format!(
        "{mode}\nAddress={addr}/{prefix}\nGateway={gateway}\n"
    ))
}

fn nameservers(nic: &str) -> Result<Vec<IpAddr>> {
    let list = if Path::new("/usr/bin/resolvectl").exists()
        || Path::new("/run/current-system/sw/bin/resolvectl").exists()
    {
        output("resolvectl", &["dns", nic])?
            .split_once(": ")
            .map(|(_, servers)| servers.to_owned())
            .unwrap_or_default()
    } else {
        read("/etc/resolv.conf")?
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                (words.next()? == "nameserver")
                    .then(|| words.next())
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let servers = list
        .split_whitespace()
        .map(str::parse::<IpAddr>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    check(
        servers
            .iter()
            .all(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()),
        "need upstream DNS addresses",
    )?;
    Ok(servers)
}

pub fn discover(check_only: bool) -> Result<String> {
    let v4 = output("ip", &["-4", "route", "show", "default"])?;
    let v6 = output("ip", &["-6", "route", "show", "default"])?;
    let mut choices = Vec::new();
    for line in v4.lines() {
        let nic = field(line, "dev").ok_or("default route without interface")?;
        let sys = Path::new("/sys/class/net").join(nic);
        if !sys.join("device").exists()
            || sys.join("master").exists()
            || read(&format!("/sys/class/net/{nic}/type"))? != "1"
        {
            continue;
        }
        check(
            !choices.contains(&nic),
            "multiple defaults on one interface",
        )?;
        println!("WAN candidate: {line}");
        choices.push(nic);
    }
    let nic = choose("WAN interface", &choices, check_only)?;
    let v4route = route(&v4, nic)?;
    let v6route = route(&v6, nic)?;
    check(
        v6.is_empty() || v6route.is_some(),
        "IPv6 default route uses another uplink",
    )?;
    let addresses = |family: &str| {
        output(
            "ip",
            &["-o", family, "addr", "show", "dev", nic, "scope", "global"],
        )
    };
    let ipv4 = family(v4route, &addresses("-4")?, false)?;
    let ipv6 = family(v6route, &addresses("-6")?, true)?;
    let mac = read(&format!("/sys/class/net/{nic}/address"))?;
    let mtu: u32 = read(&format!("/sys/class/net/{nic}/mtu"))?.parse()?;
    check(
        mac.len() == 17
            && mac.split(':').count() == 6
            && mac
                .split(':')
                .all(|b| b.len() == 2 && u8::from_str_radix(b, 16).is_ok())
            && mtu >= 1280,
        "invalid Ethernet MAC or MTU",
    )?;
    let mut config = format!(
        "[Match]\nMACAddress={mac}\n\n[Link]\nMTUBytes={mtu}\nGroup=42\n\n[Network]\n{ipv4}{ipv6}"
    );
    if [v4route, v6route]
        .into_iter()
        .flatten()
        .any(|line| field(line, "proto") == Some("static"))
    {
        let dns = nameservers(nic)?;
        check(!dns.is_empty(), "static uplink requires upstream DNS")?;
        for ip in dns {
            config.push_str(&format!("DNS={ip}\n"));
        }
    }
    config.push_str("\n[DHCPv4]\nUseHostname=no\nUseMTU=no\n\n[DHCPv6]\nUseHostname=no\n");
    println!("Selected WAN {nic}\n{config}");
    Ok(config)
}

#[test]
fn static_dual_stack() {
    for (v6, route, addr, expected) in [
        (
            false,
            "default via 192.0.2.1 dev eth0 proto static",
            "2: eth0 inet 192.0.2.17/24 scope global",
            "DHCP=no\nAddress=192.0.2.17/24\nGateway=192.0.2.1\n",
        ),
        (
            true,
            "default via 2001:db8:600::1 dev eth0 proto static metric 1024",
            "2: eth0 inet6 2001:db8:691:666f::1/40 scope global",
            "IPv6AcceptRA=no\nAddress=2001:db8:691:666f::1/40\nGateway=2001:db8:600::1\n",
        ),
    ] {
        assert_eq!(family(Some(route), addr, v6).unwrap(), expected);
        assert!(family(Some(route), &format!("{addr} dynamic"), v6).is_err());
        assert!(family(Some(route), &format!("{addr}\n{addr}"), v6).is_err());
    }
}

#[test]
fn dynamic_and_ambiguous() {
    let routes = "default dev wan0 proto dhcp\ndefault dev wan1 proto static";
    let dhcp = route(routes, "wan0").unwrap();
    assert_eq!(
        family(dhcp, "inet 192.0.2.5/24 scope global dynamic", false).unwrap(),
        "DHCP=ipv4\n"
    );
    assert!(family(dhcp, "inet 192.0.2.5/24 scope global", false).is_err());
    assert_eq!(
        family(
            Some("default dev wan0 proto ra"),
            "inet6 2001:db8::1/64 dynamic",
            true
        )
        .unwrap(),
        "IPv6AcceptRA=yes\n"
    );
    assert!(route(&routes.replace("wan1", "wan0"), "wan0").is_err());
    assert!(family(None, "inet6 2001:db8::1/64", true).is_err());
}

#[test]
fn reject_unreproducible_gateways() {
    let addr = "inet 192.0.2.12/24 scope global";
    for via in ["192.0.2.12", "198.51.100.1", "::1", "0.0.0.0"] {
        assert!(family(
            Some(&format!("default via {via} dev wan0 proto static")),
            addr,
            false
        )
        .is_err());
    }
    assert!(family(
        Some("default via fe80::1 dev wan0 proto static"),
        "inet6 2001:db8::2/64 scope global",
        true
    )
    .is_ok());
}
