use serde_yaml_ng::{Mapping, Value};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn save(path: &Path, data: &Mapping) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(serde_yaml_ng::to_string(data)?.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn read(path: &Path) -> Result<Mapping> {
    Ok(serde_yaml_ng::from_slice(&fs::read(path)?)?)
}

fn initialize(dir: &Path, seed: &Path) -> Result<()> {
    let secret = dir.join("frontend-secret.yaml");
    let path = dir.join("configuration.yaml");
    let mut initial = read(seed)?;
    let enrolled = secret.try_exists()?;
    if enrolled {
        let credentials = read(&secret)?;
        if credentials
            .get("auth_token")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err("Invalid Zigbee2MQTT frontend token".into());
        }
    } else {
        initial.insert(
            "frontend".into(),
            serde_yaml_ng::from_str("{enabled: false}")?,
        );
    }
    if !path.try_exists()? {
        return save(&path, &initial);
    }
    // Preserve generated network keys and device settings on every restart.
    let mut current = read(&path)?;
    let mut updated = match current.get("frontend") {
        Some(Value::Mapping(map)) => map.clone(),
        Some(_) => return Err("Invalid frontend configuration".into()),
        None => Mapping::new(),
    };
    let Some(Value::Mapping(managed)) = initial.remove("frontend") else {
        return Err("Missing managed frontend settings".into());
    };
    for (k, v) in managed {
        updated.insert(k, v);
    }
    if !enrolled {
        updated.remove("auth_token");
    }
    let frontend = Value::Mapping(updated);
    if current.get("frontend") != Some(&frontend) {
        current.insert("frontend".into(), frontend);
        save(&path, &current)?;
    }
    Ok(())
}

fn enroll() -> Result<()> {
    if !io::stdin().is_terminal() {
        return Err("Enrollment requires an interactive terminal".into());
    }
    // Disable echo before showing even the first prompt. A password manager
    // can submit the token immediately when it sees the prompt.
    use rustix::termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions, Termios};
    struct Restore(fs::File, Termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = tcsetattr(&self.0, OptionalActions::Now, &self.1);
        }
    }
    let tty = fs::File::open("/dev/tty")?;
    let mut quiet = tcgetattr(&tty)?;
    let restore = Restore(tty, quiet.clone());
    quiet.local_modes.remove(LocalModes::ECHO);
    tcsetattr(&restore.0, OptionalActions::Now, &quiet)?;
    let token =
        rpassword::prompt_password("New Zigbee2MQTT admin token (32+ URL-safe characters): ")?;
    if token.len() < 32
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err("Use at least 32 letters, digits, underscores or hyphens".into());
    }
    if token != rpassword::prompt_password("Confirm token: ")? {
        return Err("Tokens do not match".into());
    }
    let mut secret = Mapping::new();
    secret.insert("auth_token".into(), token.into());
    save(Path::new("./frontend-secret.yaml"), &secret)
}

fn run() -> Result<()> {
    match std::env::args().collect::<Vec<_>>().as_slice() {
        [_, arg] if arg == "--enroll" => enroll(),
        [_, seed] => initialize(Path::new("."), Path::new(seed)),
        _ => Err("Expected seed path or --enroll".into()),
    }
}

fn main() {
    if let Err(error) = run() {
        // YAML errors may contain secret values.
        if error.is::<serde_yaml_ng::Error>() {
            eprintln!("Invalid Zigbee2MQTT YAML");
        } else {
            eprintln!("{error}");
        }
        std::process::exit(1);
    }
}

#[test]
fn preserve_network_and_disable_unenrolled_frontend() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let seed = dir.join("seed");
    let config = dir.join("configuration.yaml");
    let secret = dir.join("frontend-secret.yaml");
    fs::write(
        &seed,
        "frontend: {enabled: true, auth_token: '!secret frontend-secret.yaml auth_token'}\n",
    )?;
    initialize(dir, &seed)?;
    assert_eq!(fs::metadata(&config)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(read(&config)?["frontend"]["enabled"], false);
    fs::write(
        &config,
        "advanced: {network_key: [1,2,3]}\nfrontend: {port: 42, auth_token: stale}",
    )?;
    initialize(dir, &seed)?;
    assert!(read(&config)?["frontend"].get("auth_token").is_none());
    fs::write(&secret, "auth_token: abc")?;
    initialize(dir, &seed)?;
    let current = read(&config)?;
    assert_eq!(current["frontend"]["port"], 42);
    assert_eq!(current["frontend"]["enabled"], true);
    assert_eq!(current["advanced"]["network_key"][2], 3);
    fs::write(&secret, "auth_token: null")?;
    assert!(initialize(dir, &seed).is_err());
    assert_eq!(current, read(&config)?);
    Ok(())
}
