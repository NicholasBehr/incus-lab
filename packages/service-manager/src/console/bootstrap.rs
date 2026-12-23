//! Verify an offline manifest against an independently pinned release key.
use crate::protocol::*;

fn render(data: &[u8], revision: &str) -> Result<String> {
    let m: Value = serde_json::from_slice(data)?;
    fields(&m, "host architecture revision bytes sha256")?;
    let size = num(&m["bytes"])?;
    require(
        m["host"] == "incus-cloud"
            && m["architecture"] == "x86_64-linux"
            && m["revision"] == revision
            && matches!(revision.len(), 40 | 64)
            && (1..=2_147_483_647).contains(&size),
        "expected the pinned incus-cloud x86_64 release and size",
    )?;
    let script = include_str!("bootstrap.sh")
        .replace("@revision@", hexid(revision, revision.len())?)
        .replace("@sha256@", hexid(s(&m["sha256"])?, 64)?)
        .replace("@bytes@", &size.to_string());
    let config = json!({
        "packages": ["curl", "kexec-tools", "ca-certificates"],
        "write_files": [{"path":"/usr/local/sbin/cloud-bootstrap","permissions":"0700","content":script}],
        "runcmd": [["/usr/local/sbin/cloud-bootstrap"]]
    });
    Ok(format!(
        "#cloud-config\n{}\n",
        serde_json::to_string_pretty(&config)?
    ))
}

pub(super) fn bootstrap(args: &[&str]) -> Result<()> {
    let ["incus-cloud", "--revision", revision, "--release", dir, "--signer", key] = args else {
        return Err("Usage: deploy host bootstrap incus-cloud --revision REV --release DIR --signer TRUSTED_PUBLIC_KEY".into());
    };
    let dir = Path::new(dir);
    let manifest = fs::read(dir.join("manifest.json"))?;
    let signer = fs::read_to_string(key)?;
    let temp = tempfile::tempdir()?;
    let allowed = temp.path().join("allowed");
    let key = signer
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    fs::write(&allowed, format!("release {}\n", public(&key)?))?;
    run(
        Command::new("ssh-keygen")
            .args([
                "-Y",
                "verify",
                "-n",
                "incus-cloud-installer-v1",
                "-I",
                "release",
                "-f",
            ])
            .arg(allowed)
            .arg("-s")
            .arg(dir.join("manifest.json.sig")),
        &manifest,
    )?;
    let user_data = render(&manifest, revision)?;
    eprintln!("Verified incus-cloud {revision}. Only for fresh Debian. Confirm the disk in the provider console.");
    print!("{user_data}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pins_target_digest_revision_and_size() {
        let rev = "b".repeat(64);
        let good = json!({"host":"incus-cloud","architecture":"x86_64-linux","revision":rev,"bytes":42,"sha256":"d".repeat(64)});
        let output = render(&encode(&good), &rev).unwrap();
        assert!(output.starts_with("#cloud-config\n"));
        assert!(output.contains(&format!("cloud-{rev}/installer.tar")));
        for (field, value) in [
            ("host", json!("incus-lab")),
            ("bytes", json!(0)),
            ("architecture", json!("arm")),
            ("sha256", json!("$(id)")),
            ("revision", json!("a".repeat(64))),
        ] {
            let mut bad = good.clone();
            bad[field] = value;
            assert!(render(&encode(&bad), &rev).is_err());
        }
    }
}
