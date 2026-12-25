//! Broker-minted publisher credentials travel only over the tagged peer connection.
use crate::protocol::*;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, TcpStream},
    time::Duration,
};
use zeroize::Zeroizing;

const CLIENT: &str = "/persist/etc/incus-events";

fn trusted(path: &Path, directory: bool) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    require(
        m.uid() == 0 && m.mode() & 0o022 == 0 && if directory { m.is_dir() } else { m.is_file() },
        "Unsafe publisher credential path",
    )
}

fn broker() -> Result<(String, Ipv4Addr)> {
    let line = text(run(Command::new("events").arg("_broker"), &[])?)?;
    let (host, ip) = line.trim().split_once(' ').ok_or("invalid Kafka peer")?;
    Ok((host.into(), ip.parse()?))
}

pub(crate) fn enroll(automatic: bool) -> Result<()> {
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
    if !automatic {
        println!(
            "Broker {host}:9092. Enable publishing and rotate the host password every 90 days."
        );
        require(
            matches!(
                prompt("Enroll this host to publish to the shared Kafka broker? [y/N] ")?
                    .to_lowercase()
                    .as_str(),
                "y" | "yes"
            ),
            "Cancelled.",
        )?;
    }
    install(&host)?;
    if !automatic {
        for action in ["doctor", "publish"] {
            require(Command::new("events").arg(action).status()?.success(),
                "Check the Kafka Tailscale grant and run events doctor and events publish on the host")?;
        }
        require(
            Command::new("systemctl")
                .args(["restart", "incus-events.target"])
                .status()?
                .success(),
            "Could not start host publisher",
        )?;
        println!("Host publishing enabled.");
    }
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

fn install(host: &str) -> Result<()> {
    let (peer, ip) = broker()?;
    require(peer == host, "Tagged broker changed")?;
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
        return Err("Kafka verification failed. Previous publisher configuration retained. Check Tailscale Serve and grants.".into());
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
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::slot;

    #[test]
    fn rotate_only_known_slots() {
        assert_eq!(slot("").unwrap(), b'-');
        assert_eq!(slot("incus-lab-a").unwrap(), b'a');
        assert!(slot("github-release-a").is_err());
        assert!(slot("admin").is_err());
    }
}
