//! Keep credentials off command lines and reject redirects and untrusted transports.
use super::*;
use std::io::Write;
use std::process::Stdio;

pub(super) fn quoted(s: &str) -> Result<String> {
    check(
        !s.chars().any(char::is_control),
        "control character in credential",
    )?;
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
pub fn validate(c: &Value) -> Result<()> {
    endpoint(c)?;
    for key in ["host", "sftp_host", "radarr", "sonarr"] {
        let v = string(c, key)?;
        check(
            v.contains('.')
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
            "invalid endpoint",
        )?;
        if matches!(key, "radarr" | "sonarr") {
            check(v.ends_with(".ts.net"), "use Tailscale HTTPS for managers")?;
        }
    }
    for key in [
        "username",
        "password",
        "sftp_key",
        "radarr_key",
        "sonarr_key",
    ] {
        quoted(string(c, key)?)?;
    }
    check(
        c["sftp_port"]
            .as_u64()
            .is_some_and(|p| (1..=65535).contains(&p)),
        "SFTP port",
    )?;
    check(
        string(c, "sftp_key")?.starts_with("ssh-ed25519 "),
        "pinned SSH key required",
    )?;
    for key in ["movies", "tv"] {
        let v = string(c, key)?;
        check(
            v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "invalid category",
        )?;
    }
    check(c["movies"] != c["tv"], "categories must differ")?;
    for k in ["save_root", "sftp_root"] {
        let v = string(c, k)?;
        check(
            v.starts_with('/')
                && !v.ends_with('/')
                && !v.contains("//")
                && !v.split('/').any(|x| x == ".." || x == "."),
            "invalid provider path",
        )?;
    }
    Ok(())
}
pub(super) fn endpoint(c: &Value) -> Result<String> {
    let host = string(c, "host")?;
    let port = c
        .get("port")
        .map_or(Some(443), Value::as_u64)
        .ok_or("HTTPS port")?;
    let path = c
        .get("base")
        .map_or(Some("/qbittorrent"), Value::as_str)
        .ok_or("URL base")?;
    check(
        host.contains('.')
            && host.split('.').all(|x| {
                !x.is_empty()
                    && !x.starts_with('-')
                    && x.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            && (1..=65535).contains(&port)
            && path.starts_with('/')
            && !path.contains("//")
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b)),
        "invalid qBittorrent endpoint",
    )?;
    let authority = if port == 443 {
        host.to_string()
    } else {
        format!("{host}:{port}")
    };
    Ok(format!(
        "https://{authority}{}/",
        path.trim_end_matches('/')
    ))
}
pub(super) fn request(url: &str, options: &str) -> Result<Value> {
    request_with_status(url, options, false)
}

pub(super) fn request_with_status(url: &str, options: &str, manager_write: bool) -> Result<Value> {
    let local = url.starts_with("http://127.0.0.1:");
    let mut child = Command::new("curl")
        .args([
            "-q",
            "-fsS",
            "--max-time",
            "40",
            "--proto",
            if local { "=http" } else { "=https" },
            "--config",
            "-",
            "--write-out",
            "\n%{http_code}",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child.stdin.take().unwrap().write_all(options.as_bytes())?;
    let r = child.wait_with_output()?;
    check(r.status.success(), "HTTPS request failed")?;
    let body = String::from_utf8(r.stdout)?;
    let (body, status) = body.rsplit_once('\n').ok_or("missing HTTP status")?;
    check(
        matches!(status, "200" | "204")
            || (local && matches!(status, "201" | "202"))
            || (manager_write && status == "202"),
        "unexpected HTTP response",
    )?;
    match body.trim() {
        "" | "Ok." => Ok(Value::Null),
        b => Ok(serde_json::from_str(b)?),
    }
}
pub fn qb(c: &Value, path: &str, form: &[(&str, &str)]) -> Result<Value> {
    let base = endpoint(c)?;
    let user = string(c, "username")?;
    let password = string(c, "password")?;
    let jar = if std::thread::current().name() == Some("transfer") {
        "transfer.cookies"
    } else {
        "guard.cookies"
    };
    let mut opts = format!(
        "user = {}\nreferer = {base}\ncookie = {jar}\ncookie-jar = {jar}\n",
        quoted(&format!("{user}:{password}"))?
    );
    for (key, v) in form {
        opts += &format!("data-urlencode = {}\n", quoted(&format!("{key}={v}"))?);
    }
    request(&format!("{base}api/v2/{path}"), &opts)
}
pub fn imported(c: &Value, category: &str, hash: &str) -> Result<Vec<(String, String)>> {
    let app = if category == "movies" {
        "radarr"
    } else {
        "sonarr"
    };
    let key = string(c, &format!("{app}_key"))?;
    let response = request(
        &format!(
            "https://{}/api/v3/history?downloadId={}&pageSize=1000",
            string(c, app)?,
            hash.to_ascii_uppercase()
        ),
        &format!("header = {}\n", quoted(&format!("X-Api-Key: {key}"))?),
    )?;
    Ok(response["records"]
        .as_array()
        .ok_or("history unavailable")?
        .iter()
        .filter(|r| {
            r["eventType"] == "downloadFolderImported"
                && r["downloadId"]
                    .as_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(hash))
        })
        .filter_map(|r| {
            Some((
                r["data"]["droppedPath"].as_str()?.to_owned(),
                r["data"]["importedPath"].as_str()?.to_owned(),
            ))
        })
        .collect())
}
fn sftp(c: &Value) -> Result<Command> {
    let host = string(c, "sftp_host")?;
    let port = c["sftp_port"].as_u64().ok_or("missing port")?.to_string();
    let known = if port == "22" {
        host.into()
    } else {
        format!("[{host}]:{port}")
    };
    fs::write(
        "known_hosts",
        format!("{known} {}\n", string(c, "sftp_key")?),
    )?;
    let mut cmd = Command::new("rclone")
        .args(["obscure", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    cmd.stdin
        .take()
        .unwrap()
        .write_all(string(c, "password")?.as_bytes())?;
    let result = cmd.wait_with_output()?;
    check(result.status.success(), "SFTP credential unavailable")?;
    let mut remote = Command::new("rclone");
    remote
        .env("RCLONE_CONFIG_SLOT_TYPE", "sftp")
        .env("RCLONE_CONFIG_SLOT_HOST", host)
        .env("RCLONE_CONFIG_SLOT_USER", string(c, "username")?)
        .env("RCLONE_CONFIG_SLOT_PORT", port)
        .env(
            "RCLONE_CONFIG_SLOT_PASS",
            String::from_utf8(result.stdout)?.trim(),
        )
        .env(
            "RCLONE_CONFIG_SLOT_KNOWN_HOSTS_FILE",
            env::current_dir()?.join("known_hosts"),
        )
        .env("RCLONE_CONFIG_SLOT_HOST_KEY_ALGORITHMS", "ssh-ed25519")
        .env("RCLONE_CONFIG_SLOT_SHELL_TYPE", "none")
        .env("RCLONE_CONFIG_SLOT_DISABLE_HASHCHECK", "true");
    Ok(remote)
}
pub fn probe(c: &Value) -> Result<()> {
    let status = sftp(c)?
        .args([
            "lsf",
            "--max-depth",
            "1",
            "--config",
            "/dev/null",
            "--retries",
            "1",
            "--low-level-retries",
            "1",
            "--timeout",
            "30s",
        ])
        .arg(format!("slot:{}", string(c, "sftp_root")?))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    check(status.success(), "SFTP authentication or root check failed")
}
// rclone's message and transferring fields may contain private paths. Only
// extract counters, even on failure. Progress is measured before verification.
fn counters(line: &[u8]) -> Option<(u64, u64)> {
    let record: Value = serde_json::from_slice(line).ok()?;
    let stats = &record["stats"];
    Some((stats["bytes"].as_u64()?, stats["totalBytes"].as_u64()?))
}

pub fn pull(
    c: &Value,
    remote: &str,
    dest: &Path,
    single: bool,
    file_count: usize,
    hash: &str,
) -> Result<()> {
    use std::io::{BufRead, BufReader};
    let started = std::time::Instant::now();
    let mut child = sftp(c)?
        .args([
            if single { "copyto" } else { "copy" },
            "--config",
            "/dev/null",
            "--ignore-times",
            "--transfers",
            "4",
            "--multi-thread-streams",
            if file_count == 1 { "8" } else { "4" },
            "--retries",
            "1",
            "--low-level-retries",
            "2",
            "--timeout",
            "90s",
            "--use-json-log",
            "--stats",
            "10s",
            "--stats-log-level",
            "NOTICE",
        ])
        .arg(format!("slot:{remote}"))
        .arg(dest)
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = BufReader::new(child.stderr.take().unwrap());
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("SFTP statistics pipe failed".into());
            }
            Ok(_) => {}
        }
        if let Some((bytes, total)) = counters(&line) {
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            eprintln!("transfer {hash} received {bytes}/{total} bytes in {elapsed:.1}s, average {:.1} MB/s", bytes as f64 / elapsed / 1e6);
        }
    }
    let status = child.wait()?;
    check(status.success(), "SFTP transfer failed")
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;
    #[test]
    fn only_numeric_transfer_stats() {
        assert_eq!(
            counters(br#"{"msg":"private","stats":{"bytes":8000000000,"totalBytes":9000000000}}"#),
            Some((8000000000, 9000000000))
        );
        assert_eq!(
            counters(br#"{"stats":{"bytes":"secret","totalBytes":5}}"#),
            None
        );
        assert_eq!(counters(b"invalid"), None);
    }
    #[test]
    fn https_base_is_scoped() {
        let mut c = json!({"host":"slot.example.org"});
        assert_eq!(
            endpoint(&c).unwrap(),
            "https://slot.example.org/qbittorrent/"
        );
        c["port"] = json!(8443);
        c["base"] = json!("/");
        assert_eq!(endpoint(&c).unwrap(), "https://slot.example.org:8443/");
        for path in ["//another", "/../", "/q?redirect", "/q#frag"] {
            c["base"] = json!(path);
            assert!(endpoint(&c).is_err());
        }
    }
}
