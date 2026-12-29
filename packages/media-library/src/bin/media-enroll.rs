//! Workstation wizard. One host SSH session relays scoped requests to guest receivers.
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, IsTerminal, Read, Write},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ROLES: [&str; 5] = ["radarr", "sonarr", "prowlarr", "media-library", "recyclarr"];

fn prompt(label: &str, default: &str, hidden: bool) -> Result<String> {
    eprint!("{label}");
    if !default.is_empty() {
        eprint!(" [{default}]");
    }
    eprint!(" > ");
    io::stderr().flush()?;
    let echo = hidden && io::stdin().is_terminal();
    if echo && !Command::new("stty").arg("-echo").status()?.success() {
        return Err("cannot disable echo".into());
    }
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    if echo {
        Command::new("stty").arg("echo").status()?;
        eprintln!();
    }
    if read? == 0 {
        return Err("cancelled".into());
    }
    let input = line.trim_end_matches(['\r', '\n']);
    let value = if input.is_empty() { default } else { input };
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err("invalid input".into());
    }
    Ok(value.to_owned())
}

// Only the host needs to be visible to the operator. Workers have no inbound grants.
fn target(status: &Value) -> Result<String> {
    let suffix = status["MagicDNSSuffix"]
        .as_str()
        .filter(|s| {
            s.ends_with(".ts.net")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        })
        .ok_or("MagicDNS unavailable")?;
    let name = format!("incus-lab.{suffix}.");
    let matches = status["Peer"]
        .as_object()
        .ok_or("no peers")?
        .values()
        .filter(|p| {
            p["DNSName"] == name
                && p["Online"] == true
                && p["Tags"]
                    .as_array()
                    .is_some_and(|tags| tags.contains(&json!("tag:incus-host")))
        })
        .count();
    if matches != 1 {
        return Err(format!("expected one online {name} with tag:incus-host").into());
    }
    Ok(suffix.to_owned())
}

// The remote command consists only of fixed process wiring. Each pipeline reads
// one JSON line. Wait for its response before sending another so head cannot
// consume the next request. No operator input is interpolated into the command.
fn wiring() -> String {
    let mut script = String::from("set -eo pipefail");
    for role in ROLES.into_iter().chain(["media-library"]) {
        script.push_str(&format!("; printf {role}:; head -n 1 | /run/current-system/sw/bin/incus --force-local --project prod exec {role} -T -- /run/current-system/sw/bin/media-enrollment-receive"));
    }
    for (role, action) in [
        ("radarr", "public"),
        ("sonarr", "public"),
        ("media-library", "public"),
        ("media-library", "authorize"),
        ("radarr", "connect"),
        ("sonarr", "connect"),
    ] {
        script.push_str(&format!("; printf {role}:; head -n 1 | /run/current-system/sw/bin/incus --force-local --project prod exec {role} -T -- /run/current-system/sw/bin/library-pair {action}"));
    }
    for role in ["media-library", "radarr", "sonarr", "recyclarr", "prowlarr"] {
        script.push_str(&format!("; printf {role}:; head -n 1 | /run/current-system/sw/bin/incus --force-local --project prod exec {role} -T -- /run/current-system/sw/bin/media-enrollment-receive"));
    }
    format!("/run/wrappers/bin/sudo -k -S -p authenticate: /run/current-system/sw/bin/bash -c '{script}' 2>&1")
}

// sudo may print a multiline lecture on first use. Skip complete lines,
// never echo remote diagnostics (they can contain sensitive input).
fn read_marker(reader: impl BufRead) -> Result<Vec<u8>> {
    let mut input = reader.take(4096);
    let mut buf = Vec::new();
    loop {
        let n = input.read_until(b':', &mut buf)?;
        if n == 0 || !buf.ends_with(b":") {
            return Err("missing host relay prompt".into());
        }
        let token = buf.rsplit(|b| *b == b'\n').next().unwrap();
        if token == b"authenticate:" || ROLES.iter().any(|r| token == format!("{r}:").as_bytes()) {
            return Ok(token.to_vec());
        }
    }
}

struct Relay {
    input: std::process::ChildStdin,
    output: io::BufReader<std::process::ChildStdout>,
    child: std::process::Child,
}
impl Relay {
    fn connect(suffix: &str) -> Result<Self> {
        let mut child = Command::new("tailscale")
            .args([
                "ssh",
                &format!("admin@incus-lab.{suffix}"),
                "-T",
                "-a",
                "-oClearAllForwardings=yes",
                "-oControlPath=none",
                "-oEscapeChar=none",
                &wiring(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            input: child.stdin.take().unwrap(),
            output: io::BufReader::new(child.stdout.take().unwrap()),
            child,
        })
    }
    fn marker(&mut self) -> Result<Vec<u8>> {
        read_marker(&mut self.output)
    }
    fn send(&mut self, role: &str, action: &str, payload: &Value) -> Result<Value> {
        let mut marker = self.marker()?;
        if marker == b"authenticate:" && role == "radarr" && action == "inspect" {
            let password = prompt("Incus host sudo password", "", true)?;
            writeln!(self.input, "{password}")?;
            marker = self.marker()?;
        }
        if marker != format!("{role}:").as_bytes() {
            return Err(format!("host authentication or relay failed before {role}").into());
        }
        eprintln!("{role} {action}");
        writeln!(
            self.input,
            "{}",
            json!({"action":action,"role":role,"config":payload})
        )?;
        let mut line = String::new();
        (&mut self.output).take(32769).read_line(&mut line)?;
        serde_json::from_str(&line).map_err(|_| format!("{role} {action} failed. Check guest identity, service readiness and credentials, then rerun.").into())
    }
    fn pair(&mut self, role: &str, value: &str) -> Result<String> {
        if self.marker()? != format!("{role}:").as_bytes() {
            return Err("unexpected library peer".into());
        }
        writeln!(self.input, "{value}")?;
        let mut line = String::new();
        (&mut self.output).take(512).read_line(&mut line)?;
        let key = line.trim();
        if value == "public" {
            if key.len() != 68
                || !key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+/".contains(&c))
            {
                return Err("invalid library public key".into());
            }
        } else if key != "ok" {
            return Err(format!("library pairing failed for {role}").into());
        }
        Ok(key.to_owned())
    }
    fn finish(mut self) -> Result<()> {
        drop(self.input);
        if !self.child.wait()?.success() {
            return Err("Incus enrollment session failed".into());
        }
        Ok(())
    }
}
fn main() -> Result<()> {
    let status = Command::new("tailscale")
        .args(["status", "--json"])
        .output()?;
    if !status.status.success() {
        return Err("Tailscale unavailable".into());
    }
    let suffix = target(&serde_json::from_slice(&status.stdout)?)?;
    let mut relay = Relay::connect(&suffix)?;
    let mut managers =
        json!({"radarr":format!("radarr.{suffix}"),"sonarr":format!("sonarr.{suffix}")});
    for role in ROLES {
        let v = relay.send(role, "inspect", &Value::Null)?;
        if matches!(role, "radarr" | "sonarr") {
            managers[format!("{role}_key")] = v["key"].clone();
        }
    }
    let host = prompt("qBittorrent hostname", "", false)?;
    let port = prompt("HTTPS port", "443", false)?.parse::<u16>()?;
    let base = prompt("URL base (use / for root)", "/qbittorrent", false)?;
    let username = prompt("Username", "", false)?;
    let password = prompt("Password", "", true)?;
    let root = prompt("Absolute qBittorrent download root", "", false)?;
    let sftp = prompt("SFTP host", &host, false)?;
    let sftp_port = prompt("SFTP port", "22", false)?.parse::<u16>()?;
    let sftp_root = prompt("Absolute SFTP download root", &root, false)?;
    let pin = prompt(
        "Provider-verified Ed25519 fingerprint (SHA256:...)",
        "",
        false,
    )?;
    let client = json!({"host":host,"port":port,"base":base,"username":username,"password":password,"save_root":root});
    let mut slot = managers.clone();
    slot.as_object_mut()
        .unwrap()
        .extend(client.as_object().unwrap().clone());
    slot["sftp_host"] = json!(sftp);
    slot["sftp_port"] = json!(sftp_port);
    slot["sftp_root"] = json!(sftp_root);
    slot["fingerprint"] = json!(pin);

    relay.send("media-library", "probe", &slot)?;
    eprintln!("Dedicated qBittorrent slot required. Media Library enforces global privacy, automatic management, no extra trackers, no queueing and unlimited seeding every minute.");
    if prompt(
        "Apply this configuration to the five guests? Type APPLY",
        "cancel",
        false,
    )? != "APPLY"
    {
        return Err("cancelled".into());
    }
    let movies = relay.pair("radarr", "public")?;
    let tv = relay.pair("sonarr", "public")?;
    let library = relay.pair("media-library", "public")?;
    relay.pair("media-library", &format!("{movies} {tv}"))?;
    for manager in ["radarr", "sonarr"] {
        relay.pair(manager, &library)?;
    }
    relay.send("media-library", "apply", &slot)?;
    for role in ["radarr", "sonarr"] {
        relay.send(role, "apply", &client)?;
    }
    relay.send("recyclarr", "apply", &managers)?;
    managers["prowlarr"] = json!(format!("prowlarr.{suffix}"));
    relay.send("prowlarr", "apply", &managers)?;
    relay.finish()?;
    eprintln!("Enrollment installed. Check the service journals for pending reconciliation.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_exact_name_and_role() {
        let mut s = json!({"MagicDNSSuffix":"test.ts.net","Peer":{}});
        s["Peer"]["host"] =
            json!({"DNSName":"incus-lab.test.ts.net.","Tags":["tag:incus-host"],"Online":true});
        assert_eq!(target(&s).unwrap(), "test.ts.net");
        s["Peer"]["host"]["Tags"] = json!(["tag:sonarr"]);
        assert!(target(&s).is_err());
    }
    #[test]
    fn sudo_first_login() {
        let mut reply = &b"First use:\nNotice.\n\nauthenticate:radarr:"[..];
        assert_eq!(read_marker(&mut reply).unwrap(), b"authenticate:");
        assert_eq!(read_marker(&mut reply).unwrap(), b"radarr:");
        assert!(read_marker(&b"error: invalid"[..]).is_err());
        assert!(read_marker(&b"spoofauthenticate:"[..]).is_err());
    }
    #[test]
    fn only_fixed_guest_receivers() {
        let script = wiring();
        assert_eq!(
            script.matches("--force-local --project prod exec ").count(),
            17
        );
        assert_eq!(
            script
                .matches("-T -- /run/current-system/sw/bin/media-enrollment-receive")
                .count(),
            11
        );
        assert!(!script.contains("ssh"));
    }
}
