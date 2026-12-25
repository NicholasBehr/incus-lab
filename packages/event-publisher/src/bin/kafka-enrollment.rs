//! Serialize short-lived leases and credential rotations. Only the socket
//! peer's Tailscale identity can select the principal and authorization role.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HOSTNAME: &str = "/persist/kafka/hostname";

#[derive(Debug)]
enum Request {
    Policy,
    Issue {
        candidate: String,
        previous: Option<String>,
    },
}

fn authorize(who: &Value, ip: Ipv4Addr, request: u8) -> Result<Request> {
    let node = &who["Node"];
    let stable = node["StableID"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("missing node ID")?;
    if !node["Addresses"].as_array().is_some_and(|list| {
        list.iter().any(|a| {
            a.as_str().is_some_and(|addr| {
                let (host, mask) = addr.split_once('/').unwrap_or((addr, "32"));
                host.parse::<Ipv4Addr>() == Ok(ip) && mask.parse::<u8>().is_ok_and(|n| n <= 32)
            })
        })
    }) {
        return Err("peer address mismatch".into());
    }
    let tags = match &node["Tags"] {
        Value::Null => &[][..],
        Value::Array(tags) => tags.as_slice(),
        _ => return Err("malformed tags".into()),
    };
    if request == b'P' {
        if !tags.is_empty()
            || !who["UserProfile"]["LoginName"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            || !who["CapMap"]["incus-lab.net/kafka-policy"]
                .as_array()
                .is_some_and(|a| a.contains(&json!({"edit": true})))
        {
            return Err("admin grant required".into());
        }
        return Ok(Request::Policy);
    }
    let mut roles = tags.iter().filter_map(Value::as_str).filter(|t| {
        matches!(
            *t,
            "tag:kafka-reader" | "tag:kafka-publisher" | "tag:github-release"
        )
    });
    let role = roles.next().ok_or("no role")?;
    if roles.next().is_some() {
        return Err("conflicting roles".into());
    }
    if role == "tag:github-release" {
        if request != b'G' {
            return Err("expected a lease request".into());
        }
        return Ok(Request::Issue {
            candidate: "github-release-a".into(),
            previous: None,
        });
    }
    let (new, old) = match request {
        b'a' => ('b', 'a'),
        b'-' | b'b' => ('a', 'b'),
        _ => return Err("invalid slot".into()),
    };
    let id = format!("{:x}", Sha256::digest(stable.as_bytes()));
    let id = &id[..32];
    let account = if role == "tag:kafka-reader" {
        format!("observe-{id}")
    } else if node["Name"]
        .as_str()
        .ok_or("missing peer name")?
        .split('.')
        .next()
        == Some("incus-lab")
    {
        // Keep the original host's slots across the migration.
        "incus-lab".to_owned()
    } else {
        format!("publish-{id}")
    };
    Ok(Request::Issue {
        candidate: format!("{account}-{new}"),
        previous: Some(format!("{account}-{old}")),
    })
}

// Bound commands even when a broker, tailscaled, or a lock is unavailable.
// Credentials and policy data travel on pipes, never through argv or logs.
fn enroll(args: &[&str], input: &[u8], timeout: &str) -> Result<Vec<u8>> {
    let mut child = Command::new("timeout")
        .args(["-k", "2", timeout, "kafka-enroll"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(input);
    let out = child.wait_with_output()?;
    sent?;
    if !out.status.success() {
        return Err("broker command failed".into());
    }
    Ok(out.stdout)
}

fn policy_request(conn: &mut TcpStream) -> Result<Vec<u8>> {
    let mut buf = [0; 4096];
    let start = Instant::now();
    let mut n = 0;
    while n < buf.len() {
        conn.set_read_timeout(Some(Duration::from_secs(4).saturating_sub(start.elapsed())))?;
        let size = conn.read(&mut buf[n..])?;
        if size == 0 {
            break;
        }
        n += size;
        if buf[..n].contains(&b'\n') {
            if buf[n - 1] != b'\n' {
                break;
            }
            return Ok(buf[..n].to_vec());
        }
    }
    Err("invalid policy request".into())
}

fn exchange(
    conn: &mut TcpStream,
    user: &str,
    host: &str,
    secret: &str,
    lease: bool,
) -> Result<bool> {
    let policy = enroll(&["apply", user, host], secret.as_bytes(), "45")?;
    let policy = std::str::from_utf8(&policy)?.trim();
    let separator = if policy.is_empty() { "" } else { " " };
    writeln!(conn, "{user} {secret}{separator}{policy}")?;
    conn.set_read_timeout(Some(Duration::from_secs(if lease { 50 } else { 150 })))?;
    let mut ack = [0];
    conn.read_exact(&mut ack)?;
    Ok(ack == *b"+")
}

fn retire<'a>(candidate: &'a str, previous: Option<&'a str>, outcome: &Result<bool>) -> &'a str {
    if matches!(outcome, Ok(true)) {
        previous.unwrap_or(candidate)
    } else {
        candidate
    }
}

fn issue(mut conn: TcpStream, peer: SocketAddrV4) -> Result<()> {
    let out = Command::new("timeout")
        .args([
            "-k",
            "2",
            "5",
            "tailscale",
            "whois",
            "--json",
            &peer.to_string(),
        ])
        .output()?;
    if !out.status.success() {
        return Err("identity unavailable".into());
    }
    conn.set_read_timeout(Some(Duration::from_secs(4)))?;
    conn.set_write_timeout(Some(Duration::from_secs(4)))?;
    let mut byte = [0];
    conn.read_exact(&mut byte)?;
    match authorize(&serde_json::from_slice(&out.stdout)?, *peer.ip(), byte[0])? {
        Request::Policy => {
            let line = policy_request(&mut conn)?;
            conn.write_all(&enroll(&["policy"], &line, "40")?)?;
        }
        Request::Issue {
            candidate,
            previous,
        } => {
            let host = fs::read_to_string(HOSTNAME)?;
            let mut raw = [0u8; 32];
            fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
            let secret: String = raw.iter().map(|b| format!("{b:02x}")).collect();
            let outcome = exchange(
                &mut conn,
                &candidate,
                host.trim(),
                &secret,
                previous.is_none(),
            );
            // A disconnected or rejected candidate must never retire the working
            // slot. A release lease is retired unconditionally before serving again.
            let name = retire(&candidate, previous.as_deref(), &outcome);
            if enroll(&["revoke", name], &[], "45").is_err() {
                eprintln!("Credential retirement failed");
                std::process::exit(1);
            }
            outcome?;
            conn.write_all(b"+")?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn main() -> Result<()> {
    use socket2::{Domain, Socket, Type};
    use std::{io::ErrorKind, net::SocketAddr, path::Path, thread::sleep};
    let interface = std::env::args().nth(1).ok_or("missing interface")?;
    if interface.is_empty() || interface.contains('/') || interface == "." || interface == ".." {
        return Err("invalid enrollment interface".into());
    }
    let index = Path::new("/sys/class/net").join(&interface).join("ifindex");
    while !index.try_exists()? {
        sleep(Duration::from_secs(2));
    }
    let expected = fs::read(&index)?;
    let check = || -> Result<()> {
        if fs::read(&index)? != expected {
            return Err("enrollment interface changed".into());
        }
        Ok(())
    };
    // Set the interface restriction before binding or listening. Fail closed
    // if it disappears, including while the initial listener is being set up.
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    socket.bind_device(Some(interface.as_bytes()))?;
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 9094).into())?;
    socket.listen(8)?;
    while !Path::new(HOSTNAME).try_exists()? {
        check()?;
        sleep(Duration::from_secs(1));
    }
    enroll(&["retire-github"], &[], "60")?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let listener = std::net::TcpListener::from(socket);
    loop {
        check()?;
        let (conn, peer) = match listener.accept() {
            Ok((conn, SocketAddr::V4(peer))) => (conn, peer),
            Ok(_) => return Err("unexpected address family".into()),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => return Err(e.into()),
        };
        check()?;
        if issue(conn, peer).is_err() {
            eprintln!("Kafka enrollment denied or interrupted");
        }
        sleep(Duration::from_secs(1));
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Kafka enrollment requires Linux device binding");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(100, 100, 1, 1);
    fn identity(tags: &[&str]) -> Value {
        json!({"Node":{"Tags":tags, "StableID":"n123","Addresses":["100.100.1.1/32"], "Name":"incus-lab.example.ts.net."}})
    }

    #[test]
    fn require_connection_bound_identity_and_one_matching_role() {
        let node = identity(&["tag:kafka-reader"]);
        for (key, invalid) in [
            ("StableID", json!("")),
            ("Addresses", json!(["100.100.1.2/32"])),
            ("Tags", json!(["tag:t3"])),
        ] {
            let mut who = node.clone();
            who["Node"][key] = invalid;
            assert!(authorize(&who, IP, b'-').is_err());
        }
        assert!(authorize(&node, Ipv4Addr::LOCALHOST, b'-').is_err());
        for (tags, request) in [
            (vec!["tag:kafka-reader", "tag:kafka-publisher"], b'-'),
            (vec!["tag:kafka-reader"], b'G'),
            (vec!["tag:kafka-publisher"], b'G'),
            (vec!["tag:github-release"], b'a'),
        ] {
            assert!(authorize(&identity(&tags), IP, request).is_err());
        }
    }

    #[test]
    fn previous_slot_survives_rejection_and_disconnect() {
        for (who, prefix) in [
            (
                identity(&["tag:kafka-reader"]),
                "observe-94466eb9305cbb1792a8bad57c46d040",
            ),
            (identity(&["tag:kafka-publisher"]), "incus-lab"),
            (
                {
                    let mut second = identity(&["tag:kafka-publisher"]);
                    second["Node"]["Name"] = json!("incus-second.example.ts.net.");
                    second
                },
                "publish-94466eb9305cbb1792a8bad57c46d040",
            ),
        ] {
            for (request, new, old) in [(b'a', 'b', 'a'), (b'b', 'a', 'b'), (b'-', 'a', 'b')] {
                let Request::Issue {
                    candidate,
                    previous,
                } = authorize(&who, IP, request).unwrap()
                else {
                    panic!()
                };
                assert_eq!(candidate, format!("{prefix}-{new}"));
                assert_eq!(
                    retire(&candidate, previous.as_deref(), &Ok(true)),
                    format!("{prefix}-{old}")
                );
                for outcome in [Ok(false), Err("disconnected".into())] {
                    assert_eq!(retire(&candidate, previous.as_deref(), &outcome), candidate);
                }
            }
        }
    }

    #[test]
    fn always_retire_release_lease() {
        let Request::Issue {
            candidate,
            previous,
        } = authorize(&identity(&["tag:github-release"]), IP, b'G').unwrap()
        else {
            panic!()
        };
        assert_eq!(candidate, "github-release-a");
        for outcome in [Ok(true), Ok(false), Err("disconnected".into())] {
            assert_eq!(retire(&candidate, previous.as_deref(), &outcome), candidate);
        }
    }

    #[test]
    fn policy_requires_human_grant_and_no_tags() {
        let mut grant = identity(&[]);
        grant["UserProfile"] = json!({"LoginName":"operator"});
        grant["CapMap"] = json!({"incus-lab.net/kafka-policy":[{"edit":true}]});
        assert!(matches!(authorize(&grant, IP, b'P'), Ok(Request::Policy)));
        for key in ["UserProfile", "CapMap"] {
            let mut forbidden = grant.clone();
            forbidden[key] = json!({});
            assert!(authorize(&forbidden, IP, b'P').is_err());
        }
        for tag in [
            "tag:kafka-reader",
            "tag:kafka-publisher",
            "tag:github-release",
            "tag:app",
        ] {
            grant["Node"]["Tags"] = json!([tag]);
            assert!(authorize(&grant, IP, b'P').is_err());
        }
    }
}
