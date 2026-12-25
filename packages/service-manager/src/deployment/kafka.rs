//! Broker-minted publisher credentials travel only over the tagged peer connection.
use super::*;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, TcpStream},
    time::Duration,
};

const CLIENT: &str = "/persist/etc/incus-events";

fn dns(status: &Value) -> Result<&str> {
    let me = &status["Self"];
    require(
        status["BackendState"] == "Running"
            && me["Online"] == true
            && me["Tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|tag| tag == "tag:kafka")),
        "Kafka requires an online Tailscale identity with tag:kafka",
    )?;
    let name = s(&me["DNSName"])?;
    let host = name.strip_suffix('.').unwrap_or(name);
    require(
        matches(
            r"kafka(?:-[0-9]+)?\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.ts\.net",
            host,
        ) && host.len() <= 64,
        "Expected Kafka's Tailscale FQDN",
    )?;
    Ok(host)
}

fn trusted(path: &Path, directory: bool) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    require(
        m.uid() == 0 && m.mode() & 0o022 == 0 && if directory { m.is_dir() } else { m.is_file() },
        "Unsafe publisher credential path",
    )
}

fn identity() -> Result<String> {
    let status = read(guest("kafka", "tailscale").args(["status", "--json"]))?;
    Ok(dns(&status)?.to_owned())
}

fn broker() -> Result<(String, Ipv4Addr)> {
    let line = text(run(Command::new("events").arg("_broker"), &[])?)?;
    let (host, ip) = line.trim().split_once(' ').ok_or("invalid Kafka peer")?;
    Ok((host.into(), ip.parse()?))
}

pub(crate) fn enroll(automatic: bool, local: bool) -> Result<()> {
    let lease = fs::File::options()
        .create(true)
        .append(true)
        .open("/run/incus-kafka-enrollment.lock")?;
    lease
        .try_lock()
        .map_err(|_| "Another Kafka enrollment is active")?;
    let dir = Path::new(CLIENT);
    if automatic {
        let age = fs::metadata(dir.join("password"))?.modified()?.elapsed()?;
        if age.as_secs() < 90 * 86400 {
            return Ok(());
        }
    }
    let (host, _) = broker()?;
    let (uid, fp) = if local {
        let (kind, uid, fp) = destination("kafka")?;
        require(kind == "kafka", "Unexpected guest kind")?;
        require(
            guest("kafka", "test")
                .args(["-f", "/etc/systemd/system/kafka-enrollment.service"])
                .status()?
                .success(),
            "Upgrade the Kafka guest to 5.0.0 before setup",
        )?;
        require(identity()? == host, "Local broker differs from tagged peer")?;
        (uid, fp)
    } else {
        ("-".to_owned(), "-".to_owned())
    };
    if !automatic {
        println!(
            "Broker {host}:9092. Enable publishing and rotate the host password every 90 days."
        );
        require(
            yes(if local {
                "Configure Kafka and capture enrolled state? The guest will briefly stop."
            } else {
                "Enroll this host to publish to the shared Kafka broker?"
            })?,
            "Cancelled.",
        )?;
    }
    let work = tempfile::Builder::new()
        .prefix("incus-kafka-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/run")?;
    require(
        runner()
            .args(["with-lock", "--", BIN, "_kafka", &uid, &fp, &host])
            .arg(work.path())
            .status()?
            .success(),
        "Inspect Kafka and the lifecycle marker before retrying",
    )?;
    require(work.path().join("installed").try_exists()?, "Kafka TLS or SCRAM verification failed. Previous publisher configuration retained. Check Tailscale Serve and grants.")?;
    if automatic && Path::new("/etc/systemd/system/incus-release-listener.service").exists() {
        require(
            Command::new("systemctl")
                .args(["try-restart", "incus-release-listener.service"])
                .status()?
                .success(),
            "Restart the release listener to load the rotated password",
        )?;
    }
    Ok(())
}

fn slot(current: &str) -> Result<u8> {
    if current.is_empty() {
        return Ok(b'-');
    }
    valid("(incus-lab|publish-[0-9a-f]{32})-[ab]", current)?;
    Ok(current.as_bytes()[current.len() - 1])
}

pub(crate) fn install(uid: &str, fp: &str, host: &str, work: &Path) -> Result<()> {
    let (peer, ip) = broker()?;
    require(peer == host, "Tagged broker changed")?;
    if uid != "-" || fp != "-" {
        let (kind, current, image) = destination("kafka")?;
        require(
            kind == "kafka" && current == uid && image == fp && identity()? == host,
            "Kafka guest changed during enrollment",
        )?;
        run(
            guest("kafka", "kafka-enroll").args(["bootstrap", host]),
            &[],
        )?;
    }
    let dir = Path::new(CLIENT);
    let parent = dir.parent().unwrap();
    trusted(Path::new("/persist"), true)?;
    fs::create_dir_all(parent)?;
    trusted(parent, true)?;
    let mut prior = String::new();
    if dir.try_exists()? {
        trusted(dir, true)?;
        for item in fs::read_dir(dir)? {
            let entry = item?;
            require(
                ["hostname", "username", "password", "access"]
                    .iter()
                    .any(|f| entry.file_name() == *f),
                "Unexpected publisher files",
            )?;
            trusted(&entry.path(), false)?;
        }
        require(
            fs::read_to_string(dir.join("hostname"))? == host,
            "Kafka hostname changed",
        )?;
        prior = fs::read_to_string(dir.join("username"))?;
        require(
            !prior.is_empty() && dir.join("password").is_file(),
            "Incomplete publisher identity",
        )?;
    }
    let old = slot(&prior)?;
    let mut conn = TcpStream::connect_timeout(&(ip, 9094).into(), Duration::from_secs(10))?;
    conn.set_read_timeout(Some(Duration::from_secs(60)))?;
    conn.set_write_timeout(Some(Duration::from_secs(5)))?;
    conn.write_all(&[old])?;
    let mut packet = Zeroizing::new(String::new());
    BufReader::new((&conn).take(512)).read_line(&mut packet)?;
    let (user, password) = packet
        .strip_suffix('\n')
        .and_then(|line| line.split_once(' '))
        .ok_or("Host publisher enrollment denied. Check tag:kafka-publisher")?;
    let (password, policy) = password.split_once(' ').unwrap_or((password, ""));
    require(
        slot(user)? == if old == b'a' { b'b' } else { b'a' }
            && password.len() == 64
            && password.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid host credential",
    )?;
    let stage = tempfile::Builder::new()
        .prefix(".publisher-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    for (file, value) in [
        ("hostname", host),
        ("username", user),
        ("password", password),
    ] {
        let mut out = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(stage.path().join(file))?;
        out.write_all(value.as_bytes())?;
        out.sync_all()?;
    }
    if !policy.is_empty() {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(stage.path().join("access"))?;
        file.write_all(policy.as_bytes())?;
        file.sync_all()?;
    }
    fs::File::open(stage.path())?.sync_all()?;
    let finish = |mut stream: TcpStream, code: u8| -> Result<()> {
        stream.write_all(&[code])?;
        let mut ack = [0];
        stream.read_exact(&mut ack)?;
        require(ack == *b"+", "Unconfirmed Kafka rotation")
    };
    // Serve may need to acquire its first certificate. Keep the current slot
    // live until a new client authenticates and can see the selected leaders.
    let mut verified = false;
    for _ in 0..8 {
        if Command::new("events")
            .env("CREDENTIALS_DIRECTORY", stage.path())
            .arg("_doctor")
            .status()?
            .success()
        {
            verified = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    if !verified {
        finish(conn, b'-')?;
        return Ok(());
    }
    if dir.try_exists()? {
        run(
            Command::new("mv")
                .args(["-T", "--exchange", "--no-copy"])
                .arg(stage.path())
                .arg(dir),
            &[],
        )?;
    } else {
        fs::rename(stage.path(), dir)?;
    }
    fs::File::open(parent)?.sync_all()?;
    finish(conn, b'+')?;
    fs::write(work.join("installed"), b"ok")?;
    Ok(())
}
// Only the local T3 guest is involved. Its tailnet identity authorizes
// enrollment directly with the broker, wherever that broker is hosted.
pub(crate) fn observer_setup(n: &str) -> Result<()> {
    let (kind, uid, fp) = destination(name(n)?)?;
    require(kind == "t3code", "Expected a T3 guest")?;
    require(yes(&format!("Automatic diagnostics can incur model charges. Grant {n} read-only access via its kafka-reader tag and renew every 90 days?"))?, "Cancelled")?;
    require(
        runner()
            .args(["with-lock", "--", BIN, "_observer", n, &uid, &fp])
            .status()?
            .success(),
        "Inspect the observer and lifecycle marker before retrying",
    )?;
    require(
        observer_status(n)? != "none",
        "Check the reader tag and single online Kafka broker",
    )?;
    println!("Kafka observer ready on {n}");
    Ok(())
}

fn observer_status(n: &str) -> Result<String> {
    let slot = text(run(guest(n, "observe-enroll").arg("status"), &[])?)?;
    require(
        matches!(slot.trim(), "none" | "a" | "b"),
        "Unexpected observer slot",
    )?;
    Ok(slot.trim().to_owned())
}

pub(crate) fn observer_install(n: &str, uid: &str, fp: &str) -> Result<()> {
    let (kind, current, image) = destination(name(n)?)?;
    require(
        kind == "t3code" && current == uid && image == fp,
        "Observer identity changed",
    )?;
    let result = text(run(guest(n, "observe-enroll").arg("enable"), &[])?)?;
    require(
        result.trim() == "installed",
        "Check Tailscale reader authorization and broker availability",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_the_enrolled_kafka_identity() {
        let mut status = json!({"BackendState":"Running", "Self":{
            "DNSName":"kafka-1.example.ts.net.", "Tags":["tag:kafka"], "Online":true
        }});
        assert_eq!(dns(&status).unwrap(), "kafka-1.example.ts.net");
        for bad in [
            "kafka.example.net",
            "kafka.example.ts.net..",
            "other.example.ts.net",
        ] {
            status["Self"]["DNSName"] = json!(bad);
            assert!(dns(&status).is_err());
        }
        status["Self"]["DNSName"] = json!("kafka.example.ts.net");
        status["Self"]["Online"] = json!(false);
        assert!(dns(&status).is_err());
        status["Self"]["Online"] = json!(true);
        status["Self"]["Tags"] = json!(["tag:app"]);
        assert!(dns(&status).is_err());
    }

    #[test]
    fn rotate_only_known_slots() {
        assert_eq!(slot("").unwrap(), b'-');
        assert_eq!(slot("incus-lab-a").unwrap(), b'a');
        assert!(slot("github-release-a").is_err());
        assert!(slot("admin").is_err());
    }
}
