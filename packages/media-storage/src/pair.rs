//! Root-owned key pins. The workstation transports only public keys.
use super::*;
use std::io::BufRead;

fn checked(line: &str) -> io::Result<&str> {
    ensure(
        line.len() == 68
            && line.starts_with("AAAAC3NzaC1lZDI1NTE5AAAAI")
            && line
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b)),
        "invalid Ed25519 key",
    )?;
    Ok(line)
}

fn pin(name: &str, text: &str) -> io::Result<()> {
    if Path::new(name).try_exists()? {
        return ensure(
            fs::read_to_string(name)? == text,
            "peer key changed; review before replacing the pin",
        );
    }
    let tmp = format!(".{name}.next");
    fs::write(&tmp, text)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
    fs::File::open(&tmp)?.sync_all()?;
    fs::rename(tmp, name)?;
    fs::File::open(".")?.sync_all()
}

pub(super) fn run(args: &[String]) -> io::Result<()> {
    let [role, action] = args else {
        return Err(io::Error::other("missing role or action"));
    };
    let server = role == "media-library";
    ensure(
        server || matches!(role.as_str(), "radarr" | "sonarr"),
        "invalid service",
    )?;
    env::set_current_dir("/persist/library-keys")?;
    let lock = fs::File::open(".")?;
    lock.lock()?;
    if action == "init" {
        if !Path::new("identity").try_exists()? {
            ensure(
                Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f", "identity"])
                    .status()?
                    .success(),
                "key generation failed",
            )?;
        }
        return Ok(());
    }
    let input = io::stdin()
        .lock()
        .lines()
        .next()
        .ok_or_else(|| io::Error::other("missing key request"))??;
    match action.as_str() {
        "public" if input == "public" => {
            let out = Command::new("ssh-keygen")
                .args(["-y", "-f", "identity"])
                .output()?;
            ensure(out.status.success(), "unusable identity")?;
            println!(
                "{}",
                checked(
                    String::from_utf8_lossy(&out.stdout)
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                )?
            );
            return Ok(());
        }
        "reader" if server => {
            pin(
                "media-reader",
                &format!("restrict ssh-ed25519 {}\n", checked(&input)?),
            )?;
        }
        "authorize" if server => {
            let (a, b) = input
                .split_once(' ')
                .ok_or_else(|| io::Error::other("missing client keys"))?;
            ensure(a != b, "duplicate client key")?;
            for (peer, key) in [("radarr", checked(a)?), ("sonarr", checked(b)?)] {
                pin(
                    &format!("media-{peer}"),
                    &format!("restrict ssh-ed25519 {key}\n"),
                )?;
            }
        }
        "connect" if !server => {
            pin(
                "known_hosts",
                &format!("[media-library]:2222 ssh-ed25519 {}\n", checked(&input)?),
            )?;
            ensure(
                Command::new("systemctl")
                    .args(["start", "library-mount"])
                    .status()?
                    .success(),
                "library unavailable",
            )?;
            // The existing manager sees the new mount in its normal namespace.
            // Check its exact source and category before enrollment changes APIs.
            super::check_client(role)?;
        }
        _ => return Err(io::Error::other("unexpected pairing action")),
    }
    println!("ok");
    Ok(())
}

#[test]
fn reject_injected_options() {
    let key = format!("AAAAC3NzaC1lZDI1NTE5AAAAI{}", "A".repeat(43));
    assert!(checked(&key).is_ok());
    assert!(checked(&format!("{key}\nother")).is_err());
    assert!(checked(&key.replace('A', " ")).is_err());
}
