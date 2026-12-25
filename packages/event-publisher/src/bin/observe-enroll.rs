//! Root-only T3 enrollment. Probe an inactive slot through systemd before
//! changing the reader's current credential. Never send credentials in argv.
use event_publisher::discovery::discover;
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::fs::{symlink, MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const ROOT: &str = "/persist/observer-client";

fn lower_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

struct Credentials<'a> {
    user: &'a str,
    password: &'a str,
    access: Option<&'a str>,
}

fn credentials<'a>(packet: &'a str, slot: &str) -> Result<Credentials<'a>> {
    let mut fields = packet
        .strip_suffix('\n')
        .ok_or("incomplete response")?
        .split(' ');
    let user = fields.next().ok_or("missing username")?;
    let password = fields.next().ok_or("missing password")?;
    let access = fields.next();
    let identity = user
        .strip_prefix("observe-")
        .and_then(|id| id.rsplit_once('-'));
    if !identity.is_some_and(|(id, suffix)| lower_hex(id, 32) && suffix == slot)
        || !lower_hex(password, 64)
        || fields.next().is_some()
    {
        return Err("invalid observer credentials".into());
    }
    if let Some(raw) = access {
        let policy: serde_json::Value =
            serde_json::from_str(raw).map_err(|_| "invalid reader scope")?;
        if !policy
            .as_object()
            .is_some_and(|m| !m.is_empty() && m.values().all(|v| v == "r"))
        {
            return Err("invalid reader scope".into());
        }
    }
    Ok(Credentials {
        user,
        password,
        access,
    })
}

fn install(base: &Path, slot: &str, host: &str, value: Credentials<'_>) -> Result<()> {
    let stage = base.join(slot);
    if stage.try_exists()? {
        fs::remove_dir_all(&stage)?;
    }
    fs::create_dir(&stage)?;
    for (name, value) in [
        ("username", Some(value.user)),
        ("password", Some(value.password)),
        ("hostname", Some(host)),
        ("access", value.access),
    ] {
        if let Some(data) = value {
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(stage.join(name))?;
            file.write_all(data.as_bytes())?;
            file.sync_all()?;
        }
    }
    fs::File::open(&stage)?.sync_all()?;
    if !Command::new("systemctl")
        .args(["restart", &format!("observe-probe@{slot}.service")])
        .status()?
        .success()
    {
        fs::remove_dir_all(&stage)?;
        return Err("Kafka access probe failed".into());
    }
    let next = base.join("next");
    if next.is_symlink() {
        fs::remove_file(&next)?;
    }
    symlink(slot, &next)?;
    fs::rename(next, base.join("current"))?;
    fs::File::open(base)?.sync_all()?;
    Ok(())
}

fn rotate(base: &Path, old: &str) -> Result<()> {
    let status = Command::new("timeout")
        .args(["-k", "2", "10", "tailscale", "status", "--json"])
        .output()?;
    if !status.status.success() {
        return Err("cannot query Tailscale".into());
    }
    let (host, ip) = discover(&serde_json::from_slice(&status.stdout)?, "tag:kafka-reader")?;
    let timeout = Duration::from_secs(60);
    let mut conn = TcpStream::connect_timeout(&(ip, 9094).into(), timeout)?;
    conn.set_read_timeout(Some(timeout))?;
    conn.set_write_timeout(Some(timeout))?;
    conn.write_all(if old == "none" { b"-" } else { old.as_bytes() })?;
    let mut packet = String::new();
    BufReader::new((&conn).take(512)).read_line(&mut packet)?;
    let slot = if old == "a" { "b" } else { "a" };
    let creds = credentials(&packet, slot)?;
    if let Err(error) = install(base, slot, &host, creds) {
        let _ = conn.write_all(b"-");
        return Err(error);
    }
    conn.write_all(b"+")?;
    let mut ack = [0];
    let confirmed = conn.read_exact(&mut ack).is_ok() && ack == *b"+";
    if !Command::new("systemctl")
        .args([
            "restart",
            "observe-feed.service",
            "observe-dispatch.service",
        ])
        .status()?
        .success()
    {
        return Err("check observer services".into());
    }
    if !confirmed {
        return Err("check interrupted observer rotation".into());
    }
    if old != "none" {
        fs::remove_dir_all(base.join(old))?;
    }
    println!("installed");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [action] = args.as_slice() else {
        return Err("expected status, enable or renew".into());
    };
    if !matches!(action.as_str(), "status" | "enable" | "renew") {
        return Err("expected status, enable or renew".into());
    }
    // SAFETY: these POSIX calls have no pointer arguments. This process
    // sets its own file mode mask before making any persistent changes.
    if unsafe { libc::geteuid() } != 0 {
        return Err("root required".into());
    }
    unsafe {
        libc::umask(0o077);
    }
    if !Command::new("guest-state")
        .arg("status")
        .stdout(Stdio::null())
        .status()?
        .success()
    {
        return Err("invalid guest persistence".into());
    }
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open("/run/observer-enroll.lock")?;
    lock.lock()?;
    let base = Path::new(ROOT);
    if !base.try_exists()? {
        if action == "status" {
            println!("none");
            return Ok(());
        }
        if action == "renew" {
            return Ok(());
        }
        fs::create_dir(base)?;
    }
    let meta = base.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err("unsafe observer credential directory".into());
    }
    let active = base.join("current");
    let old = match fs::read_link(&active) {
        Ok(link) if link.as_os_str() == "a" => "a",
        Ok(link) if link.as_os_str() == "b" => "b",
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => "none",
        _ => return Err("invalid previous slot".into()),
    };
    if action == "status" {
        println!("{old}");
        return Ok(());
    }
    if action == "renew"
        && (old == "none"
            || active
                .join("password")
                .metadata()?
                .modified()?
                .elapsed()?
                .as_secs()
                < 90 * 86400)
    {
        return Ok(());
    }
    rotate(base, old)
}

#[test]
fn reader_requires_expected_slot_and_read_only_policy() {
    let prefix = format!("observe-{}-a {}", "c".repeat(32), "3".repeat(64));
    assert!(credentials(&format!("{prefix}\n"), "a").is_ok());
    assert!(credentials(&format!("{prefix} {{\"incus.health.v1\":\"r\"}}\n"), "a").is_ok());
    assert!(credentials(&format!("{prefix}\n"), "b").is_err());
    for bad in [
        "",
        " {}\n",
        " 1\n",
        " {\"incus.health.v1\":\"rw\"}\n",
        " extra fields\n",
    ] {
        assert!(credentials(&format!("{prefix}{bad}"), "a").is_err());
    }
}
