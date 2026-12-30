//! One pending refresh per manager. No media names or credentials cross the tailnet.
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    os::{fd::AsFd, unix::fs::OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const NOTIFICATION: &str = "incus-lab-jellyfin";
const REQUEST: &[u8] = b"refresh\n";
const ACK: &[u8] = b"queued\n";
const KEY: &str = "/persist/jellyfin-events/key";

fn request(port: u16, key: &str, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    if key.len() != 32 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid API key format".into());
    }
    let header = if port == 8096 {
        format!("Authorization: MediaBrowser Token=\"{key}\"")
    } else {
        format!("X-Api-Key: {key}")
    };
    let mut curl = Command::new("curl");
    curl.args([
        "-q",
        "--noproxy",
        "*",
        "--max-time",
        "10",
        "--silent",
        "--fail",
        "-X",
        method,
        "-H",
        "@-",
        "-w",
        "\n%{http_code}",
    ]);
    if let Some(value) = body {
        curl.args([
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            &value.to_string(),
        ]);
    }
    let mut child = curl
        .arg(format!("http://127.0.0.1:{port}/{path}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(child.stdin.take().unwrap(), "{header}")?;
    let out = child.wait_with_output()?;
    let response = std::str::from_utf8(&out.stdout)?;
    let (data, status) = response.rsplit_once('\n').ok_or("missing API response")?;
    if !out.status.success() || !matches!(status, "200" | "201" | "202" | "204") {
        return Err(format!("local API {method} {path} failed ({status})").into());
    }
    Ok(if data.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(data)?
    })
}

fn configure(role: &str, script: &str) -> Result<()> {
    let xml = fs::read_to_string("config.xml")?;
    let key = xml
        .split_once("<ApiKey>")
        .and_then(|(_, v)| v.split_once("</ApiKey>"))
        .ok_or("missing manager key")?
        .0
        .trim();
    let port = match role {
        "radarr" => 7878,
        "sonarr" => 8989,
        _ => return Err("unknown manager".into()),
    };
    let call = |method: &str, path: &str, body: Option<&Value>| {
        request(
            port,
            key,
            method,
            &format!("api/v3/notification{path}"),
            body,
        )
    };
    let existing = call("GET", "", None)?;
    let mut managed = existing
        .as_array()
        .ok_or("invalid notifications")?
        .iter()
        .filter(|n| n["name"] == NOTIFICATION);
    let (mut item, id) = if let Some(n) = managed.next() {
        if managed.next().is_some() || n["implementation"] != "CustomScript" {
            return Err("notification name conflict".into());
        }
        (
            n.clone(),
            Some(n["id"].as_u64().ok_or("missing notification id")?),
        )
    } else {
        let schema = call("GET", "/schema", None)?;
        (
            schema
                .as_array()
                .and_then(|a| a.iter().find(|n| n["implementation"] == "CustomScript"))
                .ok_or("missing CustomScript schema")?
                .clone(),
            None,
        )
    };
    let original = item.clone();
    item["name"] = json!(NOTIFICATION);
    item["tags"] = json!([]);
    for (key, value) in item.as_object_mut().ok_or("invalid notification")? {
        if key.starts_with("on") && value.is_boolean() {
            *value = json!(false);
        }
    }
    for flag in ["onDownload", "onUpgrade", "onRename"]
        .into_iter()
        .chain(if role == "radarr" {
            ["onMovieDelete", "onMovieFileDelete"]
        } else {
            ["onSeriesDelete", "onEpisodeFileDelete"]
        })
    {
        item[flag] = json!(true);
    }
    let path = item["fields"]
        .as_array_mut()
        .and_then(|fields| fields.iter_mut().find(|f| f["name"] == "path"))
        .ok_or("missing script path")?;
    path["value"] = json!(script);
    if let Some(id) = id {
        if original != item {
            call("PUT", &format!("/{id}"), Some(&item))?;
        }
    } else {
        call("POST", "", Some(&item))?;
    }
    Ok(())
}

fn queue(dir: &Path, role: &str, event: &str) -> Result<()> {
    match (role, event) {
        (_, "Test") => return Ok(()),
        ("radarr" | "sonarr", "Download" | "Rename")
        | ("radarr", "MovieDelete" | "MovieFileDelete")
        | ("sonarr", "SeriesDelete" | "EpisodeFileDelete") => {}
        _ => return Err("unexpected media event".into()),
    }
    fs::File::create(dir.join(".jellyfin-pending"))?.sync_all()?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

fn deliver(address: SocketAddr) -> Result<()> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(40)))?;
    stream.write_all(REQUEST)?;
    let mut reply = [0; ACK.len()];
    stream.read_exact(&mut reply)?;
    if reply != ACK {
        return Err("scan not acknowledged".into());
    }
    Ok(())
}

fn flush(dir: &Path, send: impl FnOnce() -> Result<()>) -> Result<()> {
    let pending = dir.join(".jellyfin-pending");
    let sending = dir.join(".jellyfin-sending");
    // Never discard a new event that arrives while the previous request is in flight.
    if pending.try_exists()? {
        fs::rename(pending, &sending)?;
        fs::File::open(dir)?.sync_all()?;
    }
    if !sending.try_exists()? {
        return Ok(());
    }
    send()?;
    fs::remove_file(sending)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

fn send(port: u16) -> Result<()> {
    // Outwait the reader's five-second directory cache after sealing this batch.
    std::thread::sleep(Duration::from_secs(8));
    let addr = ("jellyfin", port)
        .to_socket_addrs()?
        .find(|addr| match addr.ip() {
            std::net::IpAddr::V4(ip) => u32::from(ip) & 0xffc0_0000 == 0x6440_0000,
            std::net::IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        })
        .ok_or("Jellyfin MagicDNS address unavailable")?;
    deliver(addr)
}

fn folder(folders: &Value, location: &str, kind: &str) -> Result<String> {
    let mut matches = folders
        .as_array()
        .ok_or("invalid Jellyfin folders")?
        .iter()
        .filter(|f| f["CollectionType"] == kind && f["Locations"] == json!([location]));
    let id = matches
        .next()
        .and_then(|f| f["ItemId"].as_str())
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("declared Jellyfin library not found")?;
    if matches.next().is_some() {
        return Err("ambiguous Jellyfin library".into());
    }
    Ok(id.to_owned())
}

fn manual(libraries: &[String]) -> Result<()> {
    let lock = fs::File::open("/persist/jellyfin-events")?;
    lock.lock()?;
    if io::stdin().is_terminal() {
        return Err("supply a Jellyfin API key on stdin".into());
    }
    let mut key = String::new();
    io::stdin().take(128).read_to_string(&mut key)?;
    enroll(key.trim(), libraries)
}

fn enroll(key: &str, libraries: &[String]) -> Result<()> {
    let folders = request(8096, key, "GET", "Library/VirtualFolders", None)?;
    for [location, kind] in libraries.as_chunks::<2>().0 {
        folder(&folders, location, kind)?;
    }
    request(8096, key, "GET", "System/Info", None)?;
    let next = format!("{KEY}.next");
    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&next)?;
    file.write_all(key.as_bytes())?;
    file.sync_all()?;
    fs::rename(next, KEY)?;
    fs::File::open("/persist/jellyfin-events")?.sync_all()?;
    Ok(())
}

fn register(sqlite: &mut Command, db: &Path, key: &str) -> Result<()> {
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid pending key".into());
    }
    // Mirror Jellyfin's ApiKey constructor. A retry after a crash may only
    // reuse our own pending token. Never claim another key by display name.
    let mut child = sqlite
        .args([
            "-noinit",
            "-ifexists",
            "-batch",
            "-bail",
            "-cmd",
            ".timeout 5000",
        ])
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    writeln!(child.stdin.take().unwrap(), "
        BEGIN IMMEDIATE;
        INSERT INTO ApiKeys (Name, AccessToken, DateCreated, DateLastActivity)
        SELECT 'incus-lab-scans', '{key}', strftime('%Y-%m-%d %H:%M:%f','now'), '0001-01-01 00:00:00'
        WHERE NOT EXISTS (SELECT 1 FROM ApiKeys WHERE Name='incus-lab-scans');
        SELECT COUNT(*)=1 AND MIN(AccessToken='{key}') FROM ApiKeys WHERE Name='incus-lab-scans';
        COMMIT;")?;
    let result = child.wait_with_output()?;
    if !result.status.success() || result.stdout != b"1\n" {
        return Err(
            "cannot register scan key: check Jellyfin schema, lock or name conflict".into(),
        );
    }
    Ok(())
}

fn provision(libraries: &[String]) -> Result<()> {
    let lock = fs::File::open("/persist/jellyfin-events")?;
    lock.lock()?;
    if Path::new(KEY).try_exists()? {
        return Ok(());
    }
    let info = Command::new("curl")
        .args([
            "-q",
            "--noproxy",
            "*",
            "--max-time",
            "10",
            "-fsS",
            "http://127.0.0.1:8096/System/Info/Public",
        ])
        .output()?;
    if !info.status.success() {
        return Err("Jellyfin is not ready".into());
    }
    match serde_json::from_slice::<Value>(&info.stdout)?["StartupWizardCompleted"].as_bool() {
        Some(false) => return Ok(()),
        Some(true) => {}
        None => return Err("unknown Jellyfin setup status".into()),
    }
    let pending = Path::new("/persist/jellyfin-events/pending");
    if !pending.try_exists()? {
        let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(pending.with_extension("next"))?;
        file.write_all(uuid.trim().replace('-', "").as_bytes())?;
        file.sync_all()?;
        fs::rename(pending.with_extension("next"), pending)?;
        fs::File::open(pending.parent().unwrap())?.sync_all()?;
    }
    let key = fs::read_to_string(pending)?;
    let mut sqlite = Command::new("setpriv");
    sqlite.args([
        "--reuid=jellyfin",
        "--regid=jellyfin",
        "--clear-groups",
        "sqlite3",
    ]);
    register(
        &mut sqlite,
        Path::new("/persist/jellyfin/data/jellyfin.db"),
        &key,
    )?;
    enroll(&key, libraries)?;
    fs::remove_file(pending)?;
    Ok(())
}

fn refresh(key: &str, location: &str, kind: &str) -> Result<()> {
    // The underlying mountpoint is mode 0000. Also reject an unavailable SFTP listing.
    fs::read_dir(location)?.next().transpose()?;
    let folders = request(8096, key, "GET", "Library/VirtualFolders", None)?;
    let id = folder(&folders, location, kind)?;
    let children = request(
        8096,
        key,
        "GET",
        &format!("Items?ParentId={id}&Limit=1"),
        None,
    )?;
    let target = if children["Items"]
        .as_array()
        .ok_or("missing library items")?
        .is_empty()
    {
        "Library/Refresh".to_owned()
    } else {
        format!("Items/{id}/Refresh?metadataRefreshMode=Default&imageRefreshMode=Default")
    };
    request(8096, key, "POST", &target, None)?;
    eprintln!("Jellyfin accepted {kind} refresh");
    Ok(())
}

fn receive(mut stream: TcpStream, key: &str, location: &str, kind: &str) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    let mut bytes = [0; REQUEST.len()];
    stream.read_exact(&mut bytes)?;
    if bytes != REQUEST {
        return Err("invalid refresh signal".into());
    }
    refresh(key, location, kind)?;
    stream.write_all(ACK)?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [action, role, script] if action == "configure" => configure(role, script),
        [action, role] if action == "notify" => {
            let event = env::vars_os()
                .find(|(k, _)| k.eq_ignore_ascii_case(format!("{role}_eventtype")))
                .ok_or("missing event")?
                .1;
            queue(
                &Path::new("/persist").join(role),
                role,
                event.to_str().ok_or("invalid event")?,
            )
        }
        [action, port] if action == "send" => flush(Path::new("."), || send(port.parse()?)),
        [action, libraries @ ..] if action == "enroll" && libraries.len() == 4 => manual(libraries),
        [action, libraries @ ..] if action == "provision" && libraries.len() == 4 => {
            provision(libraries)
        }
        [action, location, kind] if action == "receive" => {
            let key =
                fs::read_to_string(Path::new(&env::var("CREDENTIALS_DIRECTORY")?).join("key"))?;
            receive(
                TcpStream::from(io::stdin().as_fd().try_clone_to_owned()?),
                &key,
                location,
                kind,
            )
        }
        _ => Err("invalid invocation".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_recovers_without_claiming_another_key() -> Result<()> {
        let db = env::temp_dir().join(format!("jf-keys-{}.db", std::process::id()));
        let mut sqlite = Command::new("sqlite3");
        let key = "0123456789abcdef0123456789abcdef";
        assert!(register(&mut sqlite, &db, key).is_err());
        assert!(!db.exists());
        assert!(Command::new("sqlite3")
            .arg(&db)
            .arg(
                "CREATE TABLE ApiKeys (Id INTEGER PRIMARY KEY, DateCreated TEXT NOT NULL,
             DateLastActivity TEXT NOT NULL, Name TEXT NOT NULL, AccessToken TEXT NOT NULL UNIQUE);
             INSERT INTO ApiKeys VALUES (1,'','','other','unrelated');"
            )
            .status()?
            .success());
        for _ in 0..2 {
            register(&mut Command::new("sqlite3"), &db, key)?;
        }
        assert!(register(
            &mut Command::new("sqlite3"),
            &db,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        )
        .is_err());
        let rows = Command::new("sqlite3")
            .arg(&db)
            .arg("SELECT Name FROM ApiKeys ORDER BY Id")
            .output()?;
        assert_eq!(rows.stdout, b"other\nincus-lab-scans\n");
        fs::remove_file(db)?;
        Ok(())
    }

    #[test]
    fn delivery_requires_acknowledgement() -> Result<()> {
        for reply in [b"queued\n".as_slice(), b"queued", b"denied\n", b""] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            let address = listener.local_addr()?;
            let peer = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = [0; REQUEST.len()];
                stream.read_exact(&mut bytes).unwrap();
                assert_eq!(bytes, *REQUEST);
                stream.write_all(reply).unwrap();
            });
            assert_eq!(deliver(address).is_ok(), reply == ACK);
            peer.join().unwrap();
        }
        Ok(())
    }

    #[test]
    fn only_exact_unique_library_matches() {
        let id = "0123456789abcdef0123456789abcdef";
        let movie = json!({"CollectionType":"movies","Locations":["/data/movies"],"ItemId":id});
        let lookup = |folders: Value| folder(&folders, "/data/movies", "movies");
        assert_eq!(lookup(json!([movie])).unwrap(), id);
        assert!(lookup(json!([movie, movie])).is_err());
        for (field, value) in [
            ("CollectionType", json!("tvshows")),
            ("Locations", json!(["/data/movies", "/other"])),
            ("ItemId", json!("../other")),
        ] {
            let mut other = movie.clone();
            other[field] = value;
            assert!(lookup(json!([other])).is_err());
        }
    }

    #[test]
    fn retries_and_events_during_delivery_survive() -> Result<()> {
        let dir = env::temp_dir().join(format!("jf-queue-{}", std::process::id()));
        fs::create_dir(&dir)?;
        queue(&dir, "sonarr", "Test")?;
        assert!(queue(&dir, "radarr", "EpisodeFileDelete").is_err());
        flush(&dir, || panic!("unexpected event"))?;
        for (role, event) in [
            ("radarr", "Download"),
            ("radarr", "MovieFileDelete"),
            ("radarr", "MovieDelete"),
            ("sonarr", "EpisodeFileDelete"),
            ("sonarr", "SeriesDelete"),
        ] {
            queue(&dir, role, event)?;
        }
        assert!(flush(&dir, || Err("unavailable".into())).is_err());
        let mut count = 0;
        flush(&dir, || {
            count += 1;
            queue(&dir, "sonarr", "Rename")
        })?;
        flush(&dir, || {
            count += 1;
            Ok(())
        })?;
        assert_eq!(count, 2);
        flush(&dir, || panic!("already delivered"))?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
