//! The host generates the password locally. Only the Kafka guest receives it on stdin.
use super::*;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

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

pub(crate) fn rotate(automatic: bool) -> Result<()> {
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
    let (kind, uid, fp) = destination("kafka")?;
    require(kind == "kafka", "Unexpected guest kind")?;
    require(
        guest("kafka", "test")
            .args(["-x", "/run/current-system/sw/bin/kafka-enroll"])
            .status()?
            .success(),
        "Upgrade the Kafka guest to 2.0.0 before setup",
    )?;
    let host = identity()?;
    if !automatic {
        println!(
            "Broker {host}:9092. Enable publishing and rotate the host password every 90 days."
        );
        require(
            yes("Configure Kafka and capture enrolled state? The guest will briefly stop.")?,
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
    require(work.path().join("installed").try_exists()?, "Kafka TLS or SCRAM verification failed. Previous publisher configuration retained. Check Tailscale Serve and grants.")
}

fn slots(current: &str) -> Result<(&'static str, &'static str)> {
    match current {
        "" | "incus-lab-b" => Ok(("incus-lab-a", "incus-lab-b")),
        "incus-lab-a" => Ok(("incus-lab-b", "incus-lab-a")),
        _ => Err("Unexpected Kafka principal".into()),
    }
}

pub(crate) fn install(uid: &str, fp: &str, host: &str, work: &Path) -> Result<()> {
    let (kind, current, image) = destination("kafka")?;
    require(
        kind == "kafka" && current == uid && image == fp && identity()? == host,
        "Kafka guest changed during enrollment",
    )?;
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
                ["hostname", "username", "password"]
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
    let (user, old) = slots(&prior)?;
    let password = Zeroizing::new(random(32)?);
    let stage = tempfile::Builder::new()
        .prefix(".publisher-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    for (file, value) in [
        ("hostname", host),
        ("username", user),
        ("password", password.as_str()),
    ] {
        let mut out = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(stage.path().join(file))?;
        out.write_all(value.as_bytes())?;
        out.sync_all()?;
    }
    fs::File::open(stage.path())?.sync_all()?;
    run(
        guest("kafka", "kafka-enroll").args(["apply", user, host]),
        password.as_bytes(),
    )
    .map_err(|_| "Kafka provisioning failed. Inspect the guest journal")?;
    let revoke = |name: &str| run(guest("kafka", "kafka-enroll").args(["revoke", name]), &[]);
    // Serve may need to acquire its first certificate. Keep the current slot
    // live until a new client authenticates and can see all seven leaders.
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
        revoke(user)?;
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
    revoke(old)?;
    fs::write(work.join("installed"), b"ok")?;
    Ok(())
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
        let (a, b) = slots("").unwrap();
        assert_eq!(slots(a).unwrap(), (b, a));
        assert_eq!(slots(b).unwrap(), (a, b));
        assert!(slots("admin").is_err());
    }
}
