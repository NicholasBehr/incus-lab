//! The guest bootstrap receiver dispatches a single fixed role under its service UID.
use super::*;
use std::{
    io::{self, IsTerminal, Read, Write},
    process::Stdio,
};

pub(super) fn manager(c: &Value, role: &str) -> Result<(String, String)> {
    let host = string(c, role)?;
    check(
        host.starts_with(&format!("{role}."))
            && host.ends_with(".ts.net")
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
        "invalid MagicDNS name",
    )?;
    let key = string(c, &format!("{role}_key"))?;
    check(
        key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid manager API key",
    )?;
    Ok((format!("https://{host}"), key.into()))
}
fn pinned_key(c: &Value) -> Result<String> {
    let host = string(c, "sftp_host")?;
    check(
        !host.starts_with('-')
            && host.contains('.')
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
        "invalid file host",
    )?;
    let port = c["sftp_port"]
        .as_u64()
        .filter(|n| (1..=65535).contains(n))
        .ok_or("invalid file port")?
        .to_string();
    let scanned = Command::new("ssh-keyscan")
        .args(["-T", "8", "-p", &port, "-t", "ed25519", host])
        .stderr(Stdio::null())
        .output()?;
    let line = String::from_utf8(scanned.stdout)?;
    let mut fields = line
        .lines()
        .find(|l| !l.starts_with('#') && !l.is_empty())
        .ok_or("missing host key")?
        .split_whitespace();
    fields.next();
    check(fields.next() == Some("ssh-ed25519"), "no Ed25519 host key")?;
    let key = format!("ssh-ed25519 {}", fields.next().ok_or("missing public key")?);
    let mut child = Command::new("ssh-keygen")
        .args(["-E", "sha256", "-lf", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(child.stdin.take().unwrap(), "{key}")?;
    let out = child.wait_with_output()?;
    check(
        out.status.success()
            && String::from_utf8(out.stdout)?.split_whitespace().nth(1)
                == Some(string(c, "fingerprint")?),
        "SFTP fingerprint mismatch",
    )?;
    Ok(key)
}

fn seedbox(mut c: Value, apply: bool) -> Result<()> {
    c["movies"] = json!("movies");
    c["tv"] = json!("tv");
    c["sftp_key"] = json!(pinned_key(&c)?);
    c.as_object_mut().unwrap().remove("fingerprint");
    api::validate(&c)?;
    let original = env::current_dir()?;
    let scratch = env::temp_dir().join(format!("enrollment-{}", std::process::id()));
    fs::create_dir(&scratch)?;
    env::set_current_dir(&scratch)?;
    let result = api::probe(&c).and_then(|_| prepare(&c, apply));
    env::set_current_dir(original)?;
    fs::remove_dir_all(scratch)?;
    result?;
    if apply {
        save(Path::new("./slot.json"), &c)?;
    }
    Ok(())
}
pub fn dispatch(mode: &str, role: &str) -> Result<()> {
    check(
        matches!(
            role,
            "radarr" | "sonarr" | "prowlarr" | "media-library" | "recyclarr"
        ),
        "unknown service",
    )?;
    env::set_current_dir(format!("/persist/{role}"))?;
    // SAFETY: this single-threaded receiver has not spawned any workers.
    unsafe {
        libc::umask(0o077);
    }
    let desired = Path::new("./connections.json");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(".enrollment.lock")?;
    lock.lock()?;
    if mode == "links" {
        if desired.try_exists()? {
            links::apply(role, &serde_json::from_slice(&fs::read(desired)?)?)?;
        }
        return Ok(());
    }
    check(
        !io::stdout().is_terminal() && !io::stdin().is_terminal(),
        "use the enrollment wizard",
    )?;
    let mut input = Vec::new();
    io::stdin().take(32769).read_to_end(&mut input)?;
    check(input.len() <= 32768, "oversize request")?;
    let req: Value = serde_json::from_slice(&input)?;
    check(req["role"] == role, "wrong guest role")?;
    let action = string(&req, "action")?;
    if action == "inspect" {
        let key = if matches!(role, "radarr" | "sonarr" | "prowlarr") {
            let key = links::key()?;
            links::ready(role, &key)?;
            if role == "prowlarr" {
                None
            } else {
                Some(key)
            }
        } else {
            None
        };
        println!("{}", json!({"key":key}));
        return Ok(());
    }
    let c = &req["config"];
    check(
        action == "apply" || (role == "media-library" && action == "probe"),
        "invalid operation",
    )?;
    if role != "radarr" && role != "sonarr" {
        for name in ["radarr", "sonarr"] {
            manager(c, name)?;
        }
    }
    match role {
        "media-library" => seedbox(c.clone(), action == "apply")?,
        "recyclarr" => {
            let (radarr, rk) = manager(c, "radarr")?;
            let (sonarr, sk) = manager(c, "sonarr")?;
            save(
                Path::new("./secrets.yml"),
                &json!({"RADARR_URL":radarr,"RADARR_API_KEY":rk,"SONARR_URL":sonarr,"SONARR_API_KEY":sk}),
            )?;
        }
        _ => {
            links::validate(role, c)?;
            save(desired, c)?;
            if let Err(error) = links::apply(role, c) {
                // Wake the guest retry unit even if enrollment happened long after boot.
                fs::write(".links-retry", b"")?;
                return Err(error);
            }
        }
    }
    println!("{{}}");
    Ok(())
}
