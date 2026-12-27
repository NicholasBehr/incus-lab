//! Local qBittorrent adapter. No torrent-supplied text is executed.
use serde_json::Value;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
const HOME: &str = "/persist/qbittorrent";
const DOWNLOADS: &str = "/scratch/downloads";

fn init(template: &Path) -> Result {
    let ready = Path::new(DOWNLOADS).join(".qb-ready");
    if !ready.try_exists()? {
        let data = Path::new("qBittorrent/data");
        if data.try_exists()? {
            // A fresh scratch disk has no payloads. Preserve old resume files
            // for operator reconciliation without starting their downloads.
            fs::rename(
                data,
                format!(
                    "recovered-{}",
                    fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim()
                ),
            )?;
        }
        File::create_new(ready)?.sync_all()?;
    }
    let dir = Path::new("qBittorrent/config");
    let conf = dir.join("qBittorrent.conf");
    if conf.try_exists()? {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let mut bytes = [0u8; 28];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let token: String = bytes
        .iter()
        .map(|b| alphabet[*b as usize % alphabet.len()] as char)
        .collect();
    let key = format!("qbt_{token}");
    // Only the publisher needs the API key. Keep the profile private.
    let mut config = fs::read_to_string(template)?;
    config = config.replace("[WebUI]", &format!("[WebUI]\nAPIKey={key}"));
    for (path, data, mode) in [(Path::new("token"), key, 0o640), (&conf, config, 0o600)] {
        let tmp = path.with_extension("new");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(data.as_bytes())?;
        file.sync_all()?;
        fs::rename(tmp, path)?;
    }
    Ok(())
}

fn api(endpoint: &str, post: Option<&str>) -> Result<Value> {
    let mut key = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open("token")?
        .take(33)
        .read_to_string(&mut key)?;
    if key.len() != 32
        || !key.starts_with("qbt_")
        || !key[4..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err("invalid local API key".into());
    }
    let mut cmd = Command::new("/run/current-system/sw/bin/curl");
    cmd.args([
        "-q",
        "--noproxy",
        "*",
        "-fsS",
        "--max-time",
        "5",
        "--max-filesize",
        "33554432",
        "-H",
        "@-",
    ]);
    if let Some(body) = post {
        cmd.args(["--data", body]);
    }
    let mut child = cmd
        .arg(format!("http://127.0.0.1:8080/api/v2/{endpoint}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(child.stdin.take().unwrap(), "Authorization: Bearer {key}")?;
    let result = child.wait_with_output()?;
    if !result.status.success() {
        return Err("local qBittorrent API unavailable".into());
    }
    if post.is_some() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&result.stdout)?)
}

fn health() -> Result {
    let prefs = api("app/preferences", None)?;
    if prefs["current_network_interface"] != "tailscale0"
        || prefs["upnp"] != false
        || prefs["web_ui_address"] != "127.0.0.1"
        || prefs["save_path"].as_str().map(Path::new) != Some(Path::new(DOWNLOADS))
    {
        return Err("unexpected qBittorrent network or storage settings".into());
    }
    Ok(())
}

mod publish;

// The two top-level directories live directly on the operator-managed
// volume. Never chown an existing tree or accept links to another location.
fn prepare_media() -> Result {
    use std::os::unix::fs::{chown, DirBuilderExt, MetadataExt};
    if !Path::new("/sys/class/net/eth0").exists() {
        return Ok(()); // Isolated boot has neither NIC nor library.
    }
    let root = fs::symlink_metadata("/data")?;
    if !root.is_dir()
        || root.uid() != 0
        || root.mode() & 0o022 != 0
        || root.dev() == fs::metadata("/")?.dev()
    {
        return Err("expected a separate root-owned media volume".into());
    }
    for (path, mode) in [("/data/.qb-incoming", 0o700), ("/data/library", 0o755)] {
        match fs::DirBuilder::new().mode(mode).create(path) {
            Ok(()) => chown(path, Some(985), Some(985))?,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(err.into()),
        }
        let dir = fs::symlink_metadata(path)?;
        if !dir.is_dir()
            || dir.uid() != 985
            || dir.mode() & 0o777 != mode
            || dir.dev() != root.dev()
        {
            return Err("unexpected media directory permissions or filesystem".into());
        }
    }
    Ok(())
}

fn main() -> Result {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("prepare-media") {
        return prepare_media();
    }
    std::env::set_current_dir(HOME)?;
    match args.get(1).map(String::as_str) {
        Some("init") => init(Path::new(args.get(2).ok_or("template required")?)),
        Some("health") => health(),
        Some("publish") => publish::run(),
        _ => Err("expected init, health or publish".into()),
    }
}
