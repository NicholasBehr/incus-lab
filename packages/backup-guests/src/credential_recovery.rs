use serde::Deserialize;
use service_support::borg::{borg_recovery, verify_borg, BorgCredential};
use service_support::persistence::{check_mount, check_state_directory, Persistence};
use service_support::CredentialState;
use std::fs;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    identity: Persistence,
    state_dir: PathBuf,
    binary: PathBuf,
}

/// Deliberately separate from unattended archive operations and their credentials.
pub fn export() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("recovery export requires root on the host".into());
    }
    if unsafe { libc::isatty(0) != 1 || libc::isatty(1) != 1 } {
        return Err("Borg recovery display requires a private interactive terminal".into());
    }
    let mut config: Config = serde_json::from_slice(
        &fs::read("/etc/backup-guests-recovery.json").map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    config.identity.resolve()?;
    if config.identity.instance_type != "host" || !config.binary.is_absolute() {
        return Err("recovery export requires host configuration".into());
    }
    check_mount(&config.identity)?;
    check_state_directory(&config.state_dir, 0, 0)?;
    let credential = BorgCredential {
        binary: config.binary,
        state_dir: config.state_dir,
    };
    if !matches!(verify_borg(&credential)?, CredentialState::Ready) {
        return Err("Borg recovery material is incomplete".into());
    }
    let repository =
        fs::read_to_string(credential.state_dir.join("repository")).map_err(|e| e.to_string())?;
    let repository = repository.trim_end();
    let (id, mode, key, version) = borg_recovery(&credential, repository)?;
    let passphrase =
        fs::read_to_string(credential.state_dir.join("passphrase")).map_err(|e| e.to_string())?;
    println!("Repository: {repository}\nRepository ID: {id}\nEncryption: {mode}\nBorg: {version}");
    println!("----- Borg key export -----\n{key}----- end Borg key export -----");
    println!("----- passphrase -----\n{passphrase}----- end passphrase -----");
    println!("Save this complete record in 1Password. Keep full-access SSH recovery credentials separately and confirm recovery in a rehearsal.");
    Ok(())
}
