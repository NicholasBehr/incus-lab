#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::net::Ipv4Addr;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn managed_endpoint(contents: &str) -> Result<String> {
    let hostname = contents.strip_suffix('\n').unwrap_or(contents);
    let (node, tailnet) = hostname
        .strip_suffix(".ts.net")
        .and_then(|s| s.split_once('.'))
        .ok_or("expected Kafka tailnet hostname")?;
    let valid_node = node == "kafka"
        || node
            .strip_prefix("kafka-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    if !valid_node
        || node.len() > 63
        || !(1..=63).contains(&tailnet.len())
        || tailnet.starts_with('-')
        || tailnet.ends_with('-')
        || !tailnet
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("invalid Kafka tailnet hostname".into());
    }
    Ok(format!("{hostname}:9092"))
}

pub fn discover(status: &Value, required: &str) -> Result<(String, Ipv4Addr)> {
    if status["BackendState"] != "Running" || status["Self"]["Online"] != true {
        return Err("Tailscale is offline".into());
    }
    let mut roles = status["Self"]["Tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|t| {
            matches!(
                *t,
                "tag:kafka-reader" | "tag:kafka-publisher" | "tag:github-release"
            )
        });
    if roles.next() != Some(required) || roles.next().is_some() {
        return Err(format!("Expected exactly one Kafka client role, {required}").into());
    }
    let mut peers = status["Peer"]
        .as_object()
        .ok_or("missing peer directory")?
        .values()
        .filter(|p| {
            p["Tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|tag| tag == "tag:kafka"))
        });
    let peer = peers.next().ok_or("no tagged Kafka peer")?;
    if peers.next().is_some() || peer["Online"] != true {
        return Err("expected one online Kafka broker and no other tagged peers".into());
    }
    let host = peer["DNSName"].as_str().ok_or("missing DNS name")?;
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.contains('\n') {
        return Err("invalid broker DNS name".into());
    }
    managed_endpoint(host)?;
    let addr = peer["TailscaleIPs"]
        .as_array()
        .and_then(|ips| {
            ips.iter()
                .find_map(|ip| ip.as_str()?.parse::<Ipv4Addr>().ok())
        })
        .ok_or("missing Tailscale IPv4")?;
    Ok((host.into(), addr))
}

#[test]
fn only_one_visible_broker() {
    let peer = json!({"Tags":["tag:kafka"],"Online":true,"DNSName":"kafka.foo.ts.net.","TailscaleIPs":["100.64.0.1"]});
    let mut status = json!({"BackendState":"Running","Self":{"Online":true},"Peer":{"one":peer}});
    let discover_host = |s: &Value| discover(s, "tag:kafka-publisher");
    assert!(discover_host(&status).is_err());
    status["Self"]["Tags"] = json!(["tag:kafka-reader", "tag:kafka-publisher"]);
    assert!(discover_host(&status).is_err());
    status["Self"]["Tags"] = json!(["tag:incus-host", "tag:kafka-publisher"]);
    assert!(discover(&status, "tag:github-release").is_err());
    assert_eq!(discover_host(&status).unwrap().0, "kafka.foo.ts.net");
    status["Peer"]["one"]["Online"] = json!(false);
    assert!(discover_host(&status).is_err());
    status["Peer"]["two"] = peer;
    assert!(discover_host(&status).is_err());
}
