//! Release notifications are untrusted wake-ups. The caller receives only
//! an exit status. No GitHub identifier from Kafka is passed to the importer.
use super::*;
use event_contract::release::{ReleaseHint, TOPIC};
use rdkafka::{
    consumer::{BaseConsumer, Consumer},
    error::RDKafkaErrorCode,
    Message, Offset, TopicPartitionList,
};
use std::{
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn discover(status: &Value, required: &str) -> Result<(String, Ipv4Addr)> {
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
    let host = peer["DNSName"]
        .as_str()
        .ok_or("missing DNS name")?
        .trim_end_matches('.');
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

pub fn broker(required: &str) -> Result<(String, Ipv4Addr)> {
    if Path::new("/etc/incus-backup-synthetic-host-lab").is_file() {
        return Ok(("kafka.example.ts.net".into(), Ipv4Addr::new(10, 78, 0, 2)));
    }
    let status = Command::new("tailscale")
        .args(["status", "--json"])
        .output()?;
    if !status.status.success() {
        return Err("cannot query Tailscale".into());
    }
    discover(&serde_json::from_slice(&status.stdout)?, required)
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

pub fn publish(repository: &str, revision: &str, run_id: u64) -> Result<()> {
    let hint = ReleaseHint {
        repository: repository.into(),
        revision: revision.into(),
        run_id,
    };
    hint.validate(repository, repository.as_bytes())?;
    let (host, ip) = broker("tag:github-release")?;
    let broker = managed_endpoint(&host)?;
    let mut conn = TcpStream::connect_timeout(&(ip, 9094).into(), Duration::from_secs(8))?;
    conn.set_read_timeout(Some(Duration::from_secs(25)))?;
    conn.set_write_timeout(Some(Duration::from_secs(5)))?;
    conn.write_all(b"G")?;
    let mut packet = String::new();
    BufReader::new((&conn).take(128)).read_line(&mut packet)?;
    let password = packet
        .strip_prefix("github-release-a ")
        .and_then(|s| s.strip_suffix('\n'))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("GitHub enrollment denied")?;
    let ca = if Path::new("/etc/incus-backup-synthetic-host-lab").is_file() {
        env::var("INCUS_RELEASE_TEST_CA")?
    } else {
        "/etc/ssl/certs/ca-certificates.crt".into()
    };
    delivery::hint(
        &broker,
        &ca,
        repository,
        &serde_json::to_vec(&hint)?,
        "github-release-a",
        password,
    )?;
    conn.write_all(b"+")?;
    let mut ack = [0];
    conn.read_exact(&mut ack)?;
    if ack != *b"+" {
        return Err("unconfirmed release credential retirement".into());
    }
    Ok(())
}

fn valid_hint(repo: &str, key: Option<&[u8]>, value: Option<&[u8]>) -> bool {
    let (Some(key), Some(value)) = (key, value) else {
        return false;
    };
    value.len() <= 1024
        && serde_json::from_slice::<ReleaseHint>(value)
            .is_ok_and(|hint| hint.validate(repo, key).is_ok())
}

fn resume(previous: Option<i64>, low: i64, high: i64) -> i64 {
    // After truncation or a restore, replay from the oldest retained hint.
    previous.filter(|n| (low..=high).contains(n)).unwrap_or(low)
}

fn checkpoint(dir: &Path, name: &str, next: i64) -> Result<()> {
    let tmp = dir.join("release-offset.tmp");
    let mut out = fs::File::create(&tmp)?;
    writeln!(out, "{next}")?;
    out.sync_all()?;
    fs::rename(tmp, dir.join(name))?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub fn wait(broker: &str, ca: &str, repo: &str) -> Result<()> {
    let dir = PathBuf::from(env::var("STATE_DIRECTORY")?);
    if !permitted(TOPIC, 'r')? {
        eprintln!("Release notifications disabled by Kafka policy");
        loop {
            std::thread::park();
        }
    }
    let previous = match fs::read_to_string(dir.join("release-offset")) {
        Ok(saved) => Some(saved.trim().parse()?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    // librdkafka requires a local group id to poll. No group joins, Kafka
    // commits or offset queries. The broker grants only literal topic READ.
    let c: BaseConsumer = delivery::host_config(broker, ca)?
        .set("group.id", "incus-release-listener")
        .set("enable.auto.commit", "false")
        .set("enable.auto.offset.store", "false")
        .set("auto.offset.reset", "earliest")
        .set("queued.max.messages.kbytes", "1024")
        .set("fetch.max.bytes", "1048576")
        .create()?;
    let (low, high) = c.fetch_watermarks(TOPIC, 0, Duration::from_secs(10))?;
    let start = resume(previous, low, high);
    let mut assignment = TopicPartitionList::new();
    assignment.add_partition_offset(TOPIC, 0, Offset::Offset(start))?;
    c.assign(&assignment)?;
    eprintln!("Listening on {TOPIC} partition 0 from offset {start}");
    // Some brokers answer background coordinator lookups with a group
    // denial. We never rely on those lookups. Do propagate topic denial.
    let poll = |timeout: Duration| {
        c.poll(timeout).filter(|m| {
            !matches!(m, Err(e) if e.rdkafka_error_code() == Some(RDKafkaErrorCode::GroupAuthorizationFailed))
        })
    };
    loop {
        let Some(msg) = poll(Duration::from_secs(1)) else {
            continue;
        };
        let mut msg = msg?;
        // Coalesce a bounded burst. Any valid hint requests exactly one
        // full scan. Skip poison records without printing their contents.
        let began = Instant::now();
        let mut valid = false;
        let mut count = 0;
        let next = loop {
            count += 1;
            valid |= valid_hint(repo, msg.key(), msg.payload());
            if count >= 1024 || began.elapsed() >= Duration::from_secs(1) {
                break msg.offset() + 1;
            }
            let Some(more) = poll(Duration::from_millis(250)) else {
                break msg.offset() + 1;
            };
            msg = more?;
        };
        if valid {
            checkpoint(&dir, "release-pending", next)?;
            eprintln!(
                "Reconcile GitHub releases after {count} records through offset {}",
                next - 1
            );
            return Ok(());
        }
        checkpoint(&dir, "release-offset", next)?;
        eprintln!("Skipped {count} malformed or unrelated release records");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_after_restore_or_expiry() {
        assert_eq!(resume(Some(12), 3, 14), 12);
        assert_eq!(resume(Some(14), 3, 14), 14);
        assert_eq!(resume(Some(1), 3, 14), 3);
        assert_eq!(resume(Some(20), 3, 14), 3);
        assert_eq!(resume(None, 3, 14), 3);
    }

    #[test]
    fn ignore_foreign_or_malformed_records() {
        let repo = "example/lab";
        let key = Some(repo.as_bytes());
        let mut value = json!({"repository":repo,"revision":"a".repeat(64),"run_id":23});
        let body = serde_json::to_vec(&value).unwrap();
        assert!(valid_hint(repo, key, Some(&body)));
        assert!(!valid_hint(repo, None, Some(&body)));
        assert!(!valid_hint(repo, key, None));
        assert!(!valid_hint("foreign/lab", key, Some(&body)));
        assert!(!valid_hint(repo, key, Some(&[b' '; 1025])));
        value["command"] = json!("upgrade");
        assert!(!valid_hint(
            repo,
            key,
            Some(&serde_json::to_vec(&value).unwrap())
        ));
    }
}
