//! Workstation wizard. Only the selected guest's payload travels on each SSH stdin.
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal, Write},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ROLES: [&str; 5] = ["radarr", "sonarr", "prowlarr", "media-sync", "recyclarr"];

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

fn targets(status: &Value) -> Result<BTreeMap<&'static str, String>> {
    let suffix = status["MagicDNSSuffix"]
        .as_str()
        .filter(|s| {
            s.ends_with(".ts.net")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        })
        .ok_or("MagicDNS unavailable")?;
    let peers = status["Peer"].as_object().ok_or("no peers")?;
    let mut out = BTreeMap::new();
    for role in ROLES {
        let name = format!("{role}.{suffix}");
        let matches = peers
            .values()
            .filter(|p| {
                p["DNSName"] == format!("{name}.")
                    && p["Online"] == true
                    && p["Tags"]
                        .as_array()
                        .is_some_and(|tags| tags.contains(&json!(format!("tag:{role}"))))
            })
            .count();
        if matches != 1 {
            return Err(format!("expected one online {name} with tag:{role}").into());
        }
        out.insert(role, name);
    }
    Ok(out)
}
fn send(
    targets: &BTreeMap<&str, String>,
    role: &str,
    action: &str,
    payload: &Value,
) -> Result<Value> {
    let account = match role {
        "radarr" => "media-radarr",
        "sonarr" => "media-sonarr",
        _ => role,
    };
    eprintln!("{role} {action}");
    let mut child = Command::new("tailscale")
        .arg("ssh")
        .arg(format!("{account}@{}", targets[role]))
        .arg("media-enroll")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let request = json!({"action":action,"role":role,"config":payload});
    writeln!(child.stdin.take().unwrap(), "{request}")?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(
            format!("{role} {action} failed. Correct the problem and rerun enrollment.").into(),
        );
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn main() -> Result<()> {
    let status = Command::new("tailscale")
        .args(["status", "--json"])
        .output()?;
    if !status.status.success() {
        return Err("Tailscale unavailable".into());
    }
    let nodes = targets(&serde_json::from_slice(&status.stdout)?)?;
    let mut managers = json!({"radarr":nodes["radarr"],"sonarr":nodes["sonarr"]});
    for role in ROLES {
        let v = send(&nodes, role, "inspect", &Value::Null)?;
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

    send(&nodes, "media-sync", "probe", &slot)?;
    if prompt(
        "Apply this configuration to the five guests? Type APPLY",
        "cancel",
        false,
    )? != "APPLY"
    {
        return Err("cancelled".into());
    }
    send(&nodes, "media-sync", "apply", &slot)?;
    for role in ["radarr", "sonarr"] {
        send(&nodes, role, "apply", &client)?;
    }
    send(&nodes, "recyclarr", "apply", &managers)?;
    managers["prowlarr"] = json!(nodes["prowlarr"]);
    send(&nodes, "prowlarr", "apply", &managers)?;
    eprintln!("Enrollment installed. Check the service journals for pending reconciliation.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_exact_name_and_role() {
        let mut s = json!({"MagicDNSSuffix":"test.ts.net","Peer":{}});
        for r in ROLES {
            s["Peer"][r] = json!({"DNSName":format!("{r}.test.ts.net."),"Tags":[format!("tag:{r}")],"Online":true});
        }
        assert!(targets(&s).is_ok());
        s["Peer"]["radarr"]["Tags"] = json!(["tag:sonarr"]);
        assert!(targets(&s).is_err());
    }
}
