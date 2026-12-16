use crate::CredentialState as State;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub struct BorgCredential {
    pub binary: PathBuf,
    pub state_dir: PathBuf,
}

pub fn output(mut cmd: Command) -> Result<Output, String> {
    cmd.stdin(Stdio::null()).output().map_err(|e| e.to_string())
}

pub fn borg_host(repository: &str) -> Result<&str, String> {
    let address = repository
        .strip_prefix("ssh://")
        .ok_or("repository must be an ssh:// URL")?;
    let (account, path) = address
        .split_once("/./")
        .ok_or("repository must include /./REPO")?;
    let (user, host) = account
        .split_once('@')
        .ok_or("repository must include USER@HOST")?;
    if user.is_empty()
        || host.is_empty()
        || path.is_empty()
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || host.split('.').any(|label| {
            label.is_empty()
                || !label.as_bytes()[0].is_ascii_alphanumeric()
                || !label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
        })
    {
        return Err("repository URL contains unsupported characters".into());
    }
    Ok(host)
}

pub fn borg_output(c: &BorgCredential, arguments: &[&str]) -> Result<String, String> {
    run_borg(c, "borg", arguments)
}

fn run_borg(c: &BorgCredential, executable: &str, arguments: &[&str]) -> Result<String, String> {
    let known_path = c.state_dir.join("known-hosts");
    let result = Command::new(executable)
        .args(arguments)
        .env_clear()
        .env("HOME", "/root")
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("BORG_PASSCOMMAND", format!("/run/current-system/sw/bin/cat {}", c.state_dir.join("passphrase").display()))
        .env("BORG_RSH", format!("/run/current-system/sw/bin/ssh -i {} -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile={} -o PasswordAuthentication=no", c.state_dir.join("append-only-key").display(), known_path.display()))
        .stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "Borg command failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    String::from_utf8(result.stdout).map_err(|e| e.to_string())
}

pub fn borg_recovery(
    c: &BorgCredential,
    repository: &str,
) -> Result<(String, String, String, String), String> {
    borg_host(repository)?;
    let known_path = c.state_dir.join("known-hosts");
    let metadata = fs::symlink_metadata(&known_path)
        .map_err(|_| "pin the provider SSH host key before recovery export")?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != 0
        || metadata.gid() != 0
        || metadata.permissions().mode() & 0o022 != 0
    {
        return Err("unsafe pinned SSH host key file".into());
    }
    let known_hosts = fs::read_to_string(&known_path).map_err(|e| e.to_string())?;
    if known_hosts.trim().is_empty() {
        return Err("empty pinned SSH host key file".into());
    }
    // Only the packaged backup runner supplies this adapter. Enrollment and
    // standalone builds retain the public CLI and the same isolated environment.
    let helper = option_env!("BORG_RECOVERY_HELPER");
    let (info, version) = if let Some(helper) = helper {
        let info: serde_json::Value =
            serde_json::from_str(&run_borg(c, helper, &["key", "export", repository, "-"])?)
                .map_err(|_| "invalid Borg recovery response")?;
        let version = info["version"]
            .as_str()
            .filter(|v| v.starts_with("borg 1."))
            .ok_or("recovery export requires Borg 1.x")?
            .to_owned();
        (info, version)
    } else {
        let version = borg_output(c, &["--version"])?.trim().to_owned();
        if !version.starts_with("borg 1.") {
            return Err("recovery export requires Borg 1.x".into());
        }
        let info: serde_json::Value =
            serde_json::from_str(&borg_output(c, &["info", "--json", repository])?)
                .map_err(|e| e.to_string())?;
        (info, version)
    };
    let id = info["repository"]["id"]
        .as_str()
        .ok_or("Borg repository ID unavailable")?;
    let mode = info["encryption"]["mode"]
        .as_str()
        .ok_or("Borg encryption mode unavailable")?;
    if id.len() != 64
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(mode, "repokey" | "repokey-blake2")
    {
        return Err("unexpected Borg repository ID or encryption mode".into());
    }
    let export = if helper.is_some() {
        info["export"]
            .as_str()
            .ok_or("missing Borg key export")?
            .to_owned()
    } else {
        borg_output(c, &["key", "export", repository, "-"])?
    };
    if export.lines().next() != Some(&format!("BORG_KEY {id}")) {
        return Err("Borg key export was empty or invalid".into());
    }
    Ok((id.into(), mode.into(), export, version))
}

pub fn private_file(path: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != 0
        || metadata.gid() != 0
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(format!("unsafe Borg credential file: {}", path.display()));
    }
    Ok(true)
}

pub fn verify_borg_material(c: &BorgCredential) -> Result<State, String> {
    let paths = ["passphrase", "append-only-key"];
    let mut present = 0;
    for file in paths {
        if private_file(&c.state_dir.join(file))? {
            present += 1;
        }
    }
    if present == 0 {
        return Ok(State::Missing);
    }
    if present != paths.len() {
        return Ok(State::Invalid("incomplete Borg recovery set".into()));
    }
    let value = fs::read_to_string(c.state_dir.join("passphrase")).map_err(|e| e.to_string())?;
    if value.is_empty()
        || value.len() > 4097
        || !value.ends_with('\n')
        || value[..value.len() - 1].contains('\n')
        || value[..value.len() - 1].contains('\r')
    {
        return Ok(State::Invalid("invalid Borg passphrase".into()));
    }
    let path = c.state_dir.join("append-only-key");
    let public = c.state_dir.join("append-only-key.pub");
    let public_metadata = fs::symlink_metadata(&public).map_err(|e| e.to_string())?;
    if !public_metadata.is_file()
        || public_metadata.file_type().is_symlink()
        || public_metadata.uid() != 0
        || public_metadata.gid() != 0
        || public_metadata.permissions().mode() & 0o022 != 0
    {
        return Ok(State::Invalid(
            "Borg public key is missing or unsafe".into(),
        ));
    }
    let actual = output({
        let mut cmd = Command::new(&c.binary);
        cmd.args(["-y", "-f"]).arg(&path);
        cmd
    })?;
    if !actual.status.success()
        || actual
            .stdout
            .split(|b| *b == b' ')
            .take(2)
            .collect::<Vec<_>>()
            != fs::read(&public)
                .map_err(|e| e.to_string())?
                .split(|b| *b == b' ')
                .take(2)
                .collect::<Vec<_>>()
    {
        return Ok(State::Invalid("Borg private/public key mismatch".into()));
    }
    Ok(State::Ready)
}

pub fn verify_borg(c: &BorgCredential) -> Result<State, String> {
    let material = verify_borg_material(c)?;
    if !matches!(material, State::Ready) {
        return Ok(material);
    }
    for file in ["known-hosts", "repository"] {
        if !private_file(&c.state_dir.join(file))? {
            return Ok(State::Invalid(format!(
                "Borg enrollment is incomplete: {file}"
            )));
        }
    }
    let repository =
        fs::read_to_string(c.state_dir.join("repository")).map_err(|e| e.to_string())?;
    let host = match borg_host(repository.trim_end()) {
        Ok(host) => host,
        Err(error) => return Ok(State::Invalid(error)),
    };
    let known_hosts =
        fs::read_to_string(c.state_dir.join("known-hosts")).map_err(|e| e.to_string())?;
    if !known_hosts.starts_with(&format!("{host} ssh-rsa ")) || known_hosts.lines().count() != 1 {
        return Ok(State::Invalid(
            "Borg SSH host key does not match repository host".into(),
        ));
    }
    Ok(State::Ready)
}
