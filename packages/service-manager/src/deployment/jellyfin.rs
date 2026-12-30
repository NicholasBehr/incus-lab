//! Initial pairing runs under the existing deploy setup lifecycle lock.
use super::{destination, incus};
use crate::protocol::*;

const OWNER: &str = "media-library";
const PIN: &str = "/persist/library-reader/known_hosts";

pub(super) fn pair(reader: &str) -> Result<()> {
    require(
        reader != OWNER && destination(OWNER)?.0 == OWNER,
        "Expected the media-library service",
    )?;
    exchange(reader, |name, args, input| {
        let mut cmd = incus();
        cmd.args([
            "exec",
            name,
            "-T",
            "--",
            &format!("/run/current-system/sw/bin/{}", args[0]),
        ])
        .args(&args[1..]);
        let out = run(&mut cmd, input.as_bytes()).map_err(|_| {
            format!(
                "Pairing failed on {name} during {args:?}. Inspect both guests before retrying."
            )
        })?;
        text(out)
    })?;
    println!("Read-only Media Library pairing verified. Complete Jellyfin setup over Tailscale.");
    Ok(())
}

fn exchange(
    reader: &str,
    mut exec: impl FnMut(&str, &[&str], &str) -> Result<String>,
) -> Result<()> {
    exec(reader, &["guest-state", "status"], "")?;
    exec(
        OWNER,
        &["systemctl", "is-active", "--quiet", "library-sftp"],
        "",
    )?;
    let server = exec(OWNER, &["library-pair", "public"], "public\n")?;
    let server = server.trim_end();
    let pin = format!(
        "[media-library]:2222 {}\n",
        public(&format!("ssh-ed25519 {server}"))?
    );
    let identity = exec(
        reader,
        &[
            "ssh-keygen",
            "-y",
            "-P",
            "",
            "-f",
            "/persist/library-reader/identity",
        ],
        "",
    )?;
    let mut fields = identity.split_whitespace();
    require(
        fields.next() == Some("ssh-ed25519"),
        "Expected an Ed25519 reader identity",
    )?;
    let client = fields.next().ok_or("Missing reader public key")?;
    public(&format!("ssh-ed25519 {client}"))?;
    require(
        client != server,
        "Reader and library identities must differ",
    )?;

    // Check the reader's existing trust before changing the owner's authorization.
    let existing = exec(
        reader,
        &[
            "find",
            "/persist/library-reader",
            "-maxdepth",
            "1",
            "-name",
            "known_hosts",
            "-print",
        ],
        "",
    )?;
    if !existing.is_empty() {
        require(
            existing.trim_end() == PIN && exec(reader, &["cat", PIN], "")? == pin,
            "Media Library host key changed. Review the existing pin before pairing.",
        )?;
    }
    require(
        exec(OWNER, &["library-pair", "reader"], &format!("{client}\n"))? == "ok\n",
        "Media Library rejected the reader",
    )?;
    if existing.is_empty() {
        // Publish a complete file without ever overwriting a concurrently created pin.
        let tmp = exec(
            reader,
            &["mktemp", "/persist/library-reader/.pin.XXXXXXXXXX"],
            "",
        )?;
        let tmp = tmp.trim_end();
        valid(r"/persist/library-reader/\.pin\.[a-zA-Z0-9]{10}", tmp)?;
        let publish = exec(reader, &["tee", tmp], &pin)
            .and_then(|_| exec(reader, &["ln", "-T", tmp, PIN], ""));
        let cleanup = exec(reader, &["unlink", tmp], "");
        publish?;
        cleanup?;
    }
    // Stop only the disposable migration trial. Repeating setup leaves live playback alone.
    exec(reader, &["systemctl", "start", "library-reader"], "")?;
    exec(
        reader,
        &[
            "findmnt",
            "-rn",
            "-M",
            "/data",
            "-t",
            "fuse.rclone",
            "-O",
            "ro",
        ],
        "",
    )?;
    for path in ["/data/movies", "/data/tv"] {
        exec(
            reader,
            &[
                "runuser",
                "-u",
                "jellyfin",
                "--",
                "/run/current-system/sw/bin/test",
                "-r",
                path,
            ],
            "",
        )?;
    }
    exec(reader, &["systemctl", "stop", "jellyfin-trial"], "")?;
    exec(
        reader,
        &["systemctl", "start", "jellyfin", "service-tailscale-serve"],
        "",
    )?;
    for unit in ["library-reader", "jellyfin", "service-tailscale-serve"] {
        exec(reader, &["systemctl", "is-active", "--quiet", unit], "")?;
    }
    // Jellyfin returns HTTP 200 even while startup is degraded.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let health = exec(
            reader,
            &[
                "curl",
                "-q",
                "--noproxy",
                "*",
                "-fsS",
                "--max-time",
                "4",
                "http://127.0.0.1:8096/health",
            ],
            "",
        );
        if health.as_deref().is_ok_and(|body| body.trim() == "Healthy") {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            health?;
            return Err("Jellyfin is not healthy after pairing".into());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_once_repeat_and_refuse_changed_host() -> Result<()> {
        let server = format!("AAAAC3NzaC1lZDI1NTE5AAAAI{}", "A".repeat(43));
        let client = format!("AAAAC3NzaC1lZDI1NTE5AAAAI{}", "B".repeat(43));
        let mut installed = String::new();
        let mut authorizations = 0;
        let mut starts = 0;
        let mut probes = 0;
        for attempt in 0..3 {
            let result = exchange("player", |name, args, input| {
                assert_eq!(
                    name,
                    if args[0] == "library-pair" || args.last() == Some(&"library-sftp") {
                        OWNER
                    } else {
                        "player"
                    }
                );
                match args {
                    ["library-pair", "public"] => Ok(if attempt == 2 {
                        format!("AAAAC3NzaC1lZDI1NTE5AAAAI{}", "C".repeat(43))
                    } else {
                        server.clone()
                    }),
                    ["ssh-keygen", "-y", ..] => Ok(format!("ssh-ed25519 {client} root@player\n")),
                    ["find", ..] if !installed.is_empty() => Ok(format!("{PIN}\n")),
                    ["cat", PIN] => Ok(installed.clone()),
                    ["library-pair", "reader"] => {
                        assert_eq!(input, format!("{client}\n"));
                        authorizations += 1;
                        Ok("ok\n".into())
                    }
                    ["mktemp", ..] => {
                        assert_eq!(attempt, 0);
                        Ok("/persist/library-reader/.pin.0123456789\n".into())
                    }
                    ["tee", _] => {
                        assert_eq!(
                            input,
                            format!("[media-library]:2222 ssh-ed25519 {server}\n")
                        );
                        installed = input.into();
                        Ok(installed.clone())
                    }
                    ["systemctl", "start", "library-reader"] => {
                        assert!(!installed.is_empty());
                        starts += 1;
                        Ok(String::new())
                    }
                    ["findmnt", "-rn", "-M", "/data", "-t", "fuse.rclone", "-O", "ro"]
                    | ["runuser", "-u", "jellyfin", "--", _, "-r", "/data/movies" | "/data/tv"] => {
                        Ok(String::new())
                    }
                    ["curl", ..] => {
                        probes += 1;
                        Ok(if probes == 1 { "Degraded" } else { "Healthy" }.into())
                    }
                    ["guest-state" | "systemctl" | "find" | "unlink", ..]
                    | ["ln", "-T", _, PIN] => Ok(String::new()),
                    _ => panic!("unexpected command {args:?}"),
                }
            });
            if attempt == 2 {
                assert!(result.unwrap_err().to_string().contains("host key changed"));
            } else {
                result?;
            }
        }
        assert_eq!((authorizations, starts, probes), (2, 2, 3));
        Ok(())
    }

    #[test]
    fn rejected_reader_never_publishes_a_pin() {
        let result = exchange("player", |_, args, _| match args {
            ["library-pair", "public"] => {
                Ok(format!("AAAAC3NzaC1lZDI1NTE5AAAAI{}", "A".repeat(43)))
            }
            ["ssh-keygen", ..] => Ok(format!(
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}",
                "B".repeat(43)
            )),
            ["library-pair", "reader"] => Err("reader conflict".into()),
            ["guest-state" | "find", ..] | ["systemctl", "is-active", ..] => Ok(String::new()),
            _ => panic!("unexpected mutation {args:?}"),
        });
        assert_eq!(result.unwrap_err().to_string(), "reader conflict");
    }
}
