use serde::Deserialize;
use service_support::borg::{
    borg_host, borg_output, borg_recovery, private_file, verify_borg, verify_borg_material,
    BorgCredential,
};
use service_support::persistence::{check_mount, check_state_directory, valid_name, Persistence};
#[cfg(test)]
use service_support::persistence::{parse_identity, parse_mount};
use service_support::CredentialState as State;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MANIFEST: &str = "/etc/enroll-service.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    identity: Persistence,
    credentials: Vec<Credential>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    name: String,
    kind: Kind,
    binary: PathBuf,
    state_dir: PathBuf,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    uid: u32,
    #[serde(default)]
    gid: u32,
    #[serde(default)]
    tailscale_ssh: bool,
    #[serde(default = "yes")]
    accept_dns: bool,
    #[serde(default = "netfilter_default")]
    netfilter_mode: String,
    #[serde(default)]
    git_credential_helper: bool,
    home: PathBuf,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    remote: String,
    #[serde(default)]
    endpoint: String,
}

fn yes() -> bool {
    true
}
fn netfilter_default() -> String {
    "on".into()
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Tailscale,
    Codex,
    Github,
    IncusTest,
    Borg,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("enroll-service: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let action = args
        .next()
        .ok_or("usage: enroll-service <list|status [CREDENTIAL]|enroll CREDENTIAL>")?;
    let selected = args.next();
    if args.next().is_some()
        || !matches!(action.as_str(), "list" | "status" | "enroll")
        || (action == "list" && selected.is_some())
    {
        return Err("usage: enroll-service <list|status [CREDENTIAL]|enroll CREDENTIAL>".into());
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err("run as root in the host or guest operator terminal".into());
    }
    let manifest = load_manifest()?;
    check_mount(&manifest.identity)?;
    let chosen: Vec<&Credential> = match selected {
        Some(ref name) => vec![manifest
            .credentials
            .iter()
            .find(|c| &c.name == name)
            .ok_or_else(|| format!("undeclared credential: {name}"))?],
        None if action == "enroll" => {
            return Err(format!("{action} requires a credential name"));
        }
        None => manifest.credentials.iter().collect(),
    };

    let mut incomplete = false;
    for credential in chosen {
        if action == "list" {
            println!("{}", credential.name);
            continue;
        }
        if let Err(error) = check_state_dir(credential) {
            if action == "enroll" {
                return Err(error);
            }
            println!("{}: invalid state directory", credential.name);
            incomplete = true;
            continue;
        }
        let mut state = verify(credential)?;
        if action == "enroll"
            && matches!(credential.kind, Kind::Tailscale)
            && matches!(state, State::Invalid(_))
        {
            if !terminal() {
                return Err("Tailscale replacement requires an interactive terminal".into());
            }
            if let State::Invalid(reason) = &state {
                println!("{reason}");
            }
            if prompt("If this device identity was revoked, resolve any name conflict first, then type replace to log it out and enroll a new identity: ")?
                != "replace"
            {
                return Err("existing Tailscale identity kept; resolve the mismatch before retrying".into());
            }
            let mut logout = command(credential);
            logout.arg("logout");
            if !logout.status().map_err(|e| e.to_string())?.success() {
                return Err("Tailscale logout failed; existing identity was not replaced".into());
            }
            state = State::Missing;
        }
        if action == "enroll"
            && (matches!(state, State::Missing) || matches!(credential.kind, Kind::Borg))
        {
            if !terminal() {
                return Err(
                    "enrollment needs an interactive terminal; never pass tokens in arguments"
                        .into(),
                );
            }
            if matches!(credential.kind, Kind::IncusTest) {
                println!(
                    "On the Incus host, generate a one-time test-only trust token:\n  sudo incus --force-local config trust add {} --restricted --projects test\nEnter that token only at the prompt below.",
                    manifest.identity.service
                );
            }
            enroll(credential)?;
            state = verify(credential)?;
        }
        if action == "enroll" && matches!(state, State::Ready) && credential.git_credential_helper {
            let mut cmd = command(credential);
            cmd.args(["auth", "setup-git", "--hostname", "github.com"]);
            if !output(cmd)?.status.success() {
                return Err("Git credential helper setup failed".into());
            }
            // gh records its own store path. Normalize to the current system so
            // persisted Git configuration survives root rotation and GC.
            for host in ["github.com", "gist.github.com"] {
                let key = format!("credential.https://{host}.helper");
                for args in [
                    vec!["config", "--global", "--replace-all", &key, ""],
                    vec![
                        "config",
                        "--global",
                        "--add",
                        &key,
                        "!/run/current-system/sw/bin/gh auth git-credential",
                    ],
                ] {
                    let mut git =
                        command_at(credential, Path::new("/run/current-system/sw/bin/git"));
                    if !output({
                        git.args(args);
                        git
                    })?
                    .status
                    .success()
                    {
                        return Err("stable Git credential helper setup failed".into());
                    }
                }
            }
        }
        match state {
            State::Ready => println!("{}: ready", credential.name),
            State::Missing => {
                println!("{}: not enrolled", credential.name);
                incomplete = true;
            }
            State::Invalid(reason) => {
                println!("{}: {reason}", credential.name);
                incomplete = true;
            }
        }
    }
    if incomplete {
        Err("one or more credentials need operator attention".into())
    } else {
        Ok(())
    }
}

fn load_manifest() -> Result<Manifest, String> {
    let mut m: Manifest = serde_json::from_slice(&fs::read(MANIFEST).map_err(|e| e.to_string())?)
        .map_err(|e| format!("invalid manifest: {e}"))?;
    m.identity.resolve()?;
    for c in &mut m.credentials {
        if matches!(c.kind, Kind::Tailscale) {
            c.hostname.clone_from(&m.identity.service);
        }
    }
    for c in &mut m.credentials {
        if let Some(user) = &c.user {
            if c.uid != 0 || c.gid != 0 {
                return Err("declare user or numeric IDs, not both".into());
            }
            let name = std::ffi::CString::new(user.as_str()).map_err(|e| e.to_string())?;
            // Single-threaded CLI: copy the passwd IDs before another lookup.
            let entry = unsafe { libc::getpwnam(name.as_ptr()) };
            if entry.is_null() {
                return Err(format!("unknown enrollment account: {user}"));
            }
            c.uid = unsafe { (*entry).pw_uid };
            c.gid = unsafe { (*entry).pw_gid };
        }
    }
    validate_manifest(&m)?;
    Ok(m)
}

fn validate_manifest(m: &Manifest) -> Result<(), String> {
    m.identity.validate()?;
    let host = m.identity.instance_type == "host";
    let mut names = std::collections::HashSet::new();
    for c in &m.credentials {
        if c.name.is_empty()
            || !names.insert(&c.name)
            || !c.binary.is_absolute()
            || !c.home.is_absolute()
            || !c.state_dir.is_absolute()
            || c.state_dir == Path::new("/persist")
            || !matches!(c.netfilter_mode.as_str(), "on" | "off" | "nodivert")
            || (c.git_credential_helper
                && (!matches!(c.kind, Kind::Github) || c.state_dir != c.home.join(".config/gh")))
        {
            return Err("invalid credential declaration".into());
        }
        match c.kind {
            Kind::Tailscale
                if c.uid == 0 && c.gid == 0 && !c.hostname.is_empty() && !c.tag.is_empty() => {}
            Kind::Codex | Kind::Github if c.uid != 0 && c.gid != 0 => {}
            Kind::IncusTest
                if c.uid != 0
                    && c.gid != 0
                    && c.remote == "lab-test"
                    && ((c.endpoint.starts_with("https://") && c.endpoint.ends_with(":443"))
                        || c.endpoint
                            .strip_prefix("tailscale-peer:")
                            .is_some_and(valid_name)) => {}
            Kind::Borg if host && c.uid == 0 && c.gid == 0 => {}
            _ => return Err(format!("invalid {} provider settings", c.name)),
        }
    }
    Ok(())
}

fn check_state_dir(c: &Credential) -> Result<(), String> {
    check_state_directory(&c.state_dir, c.uid, c.gid).map_err(|e| format!("{}: {e}", c.name))
}

fn borg(c: &Credential) -> BorgCredential {
    BorgCredential {
        binary: c.binary.clone(),
        state_dir: c.state_dir.clone(),
    }
}

fn command(c: &Credential) -> Command {
    command_at(c, &c.binary)
}

fn command_at(c: &Credential, binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.env_clear()
        .env("HOME", &c.home)
        .env("PATH", "/run/current-system/sw/bin")
        .current_dir(&c.home);
    for key in ["TERM", "LANG"] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let uid = c.uid;
    let gid = c.gid;
    unsafe {
        cmd.pre_exec(move || {
            if libc::setgroups(0, std::ptr::null()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setgid(gid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    match c.kind {
        Kind::Codex => {
            cmd.env("CODEX_HOME", &c.state_dir);
        }
        Kind::Github => {
            cmd.env("GH_CONFIG_DIR", &c.state_dir);
        }
        Kind::IncusTest => {
            cmd.env("INCUS_CONF", &c.state_dir);
        }
        Kind::Tailscale => {}
        Kind::Borg => {}
    }
    cmd
}

fn output(mut cmd: Command) -> Result<Output, String> {
    cmd.stdin(Stdio::null()).output().map_err(|e| e.to_string())
}

fn peer_endpoint(peer: &str, dns_name: &str) -> Result<String, String> {
    if !valid_name(peer) {
        return Err("invalid Tailscale peer service name".into());
    }
    let dns_name = dns_name.trim_end_matches('.');
    let (_, tailnet) = dns_name
        .split_once('.')
        .ok_or("own Tailscale FQDN is unavailable")?;
    if !tailnet.ends_with(".ts.net")
        || tailnet.split('.').count() < 3
        || !tailnet
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return Err("own Tailscale FQDN is invalid".into());
    }
    Ok(format!("https://{peer}.{tailnet}:443"))
}

fn incus_endpoint(c: &Credential) -> Result<String, String> {
    let Some(peer) = c.endpoint.strip_prefix("tailscale-peer:") else {
        return Ok(c.endpoint.clone());
    };
    let mut cmd = Command::new("/run/current-system/sw/bin/tailscale");
    cmd.args(["status", "--json", "--peers=false"])
        .env_clear()
        .env("HOME", "/root");
    let result = output(cmd)?;
    if !result.status.success() {
        return Err("Tailscale status is unavailable; enroll Tailscale first".into());
    }
    let json: serde_json::Value =
        serde_json::from_slice(&result.stdout).map_err(|e| e.to_string())?;
    if json["BackendState"] != "Running" || json["Self"]["Online"] != true {
        return Err("Tailscale is not online".into());
    }
    peer_endpoint(peer, json["Self"]["DNSName"].as_str().unwrap_or_default())
}

fn verify(c: &Credential) -> Result<State, String> {
    let mut cmd = command(c);
    match c.kind {
        Kind::Borg => verify_borg(&borg(c)),
        Kind::Tailscale => {
            if !c.state_dir.join("tailscaled.state").is_file() {
                return Ok(State::Missing);
            }
            cmd.args(["status", "--json"]);
            let result = output(cmd)?;
            if !result.status.success() {
                return Ok(State::Invalid(
                    "identity exists but Tailscale is unavailable".into(),
                ));
            }
            let json: serde_json::Value =
                serde_json::from_slice(&result.stdout).map_err(|e| e.to_string())?;
            Ok(tailscale_state(&json, c))
        }
        Kind::Codex => {
            cmd.args(["login", "status"]);
            if output(cmd)?.status.success() {
                Ok(State::Ready)
            } else {
                Ok(State::Missing)
            }
        }
        Kind::Github => {
            cmd.args(["auth", "status", "--hostname", "github.com"]);
            if output(cmd)?.status.success() {
                Ok(State::Ready)
            } else {
                Ok(State::Missing)
            }
        }
        Kind::IncusTest => {
            cmd.args(["remote", "list", "--format", "csv"]);
            let result = output(cmd)?;
            let expected = format!("{},{}", c.remote, incus_endpoint(c)?);
            if !result.status.success()
                || !String::from_utf8_lossy(&result.stdout).lines().any(|line| {
                    line.starts_with(&expected)
                        && line.as_bytes().get(expected.len()) == Some(&b',')
                })
            {
                return Ok(State::Missing);
            }
            let mut cmd = command(c);
            cmd.args(["project", "show", &format!("{}:test", c.remote)]);
            if !output(cmd)?.status.success() {
                return Ok(State::Invalid("test project is unavailable".into()));
            }
            for forbidden in ["prod", "default"] {
                let mut cmd = command(c);
                cmd.args(["project", "show", &format!("{}:{forbidden}", c.remote)]);
                let result = output(cmd)?;
                let error = String::from_utf8_lossy(&result.stderr);
                if result.status.success()
                    || !error.contains(&format!(
                        "does not have permission for project \"{forbidden}\""
                    ))
                {
                    return Ok(State::Invalid(format!(
                        "cannot prove {forbidden} project is denied"
                    )));
                }
            }
            Ok(State::Ready)
        }
    }
}

fn tailscale_state(json: &serde_json::Value, c: &Credential) -> State {
    // tailscaled writes a machine key before enrollment; an existing state file
    // with NeedsLogin must still permit the operator's interactive login.
    if json["BackendState"] == "NeedsLogin" {
        return State::Missing;
    }
    let backend = json["BackendState"].as_str().unwrap_or("unknown");
    if backend != "Running" || json["Self"]["Online"] != true {
        return State::Invalid(format!(
            "Tailscale is offline (state {backend}); check connectivity or re-enroll a revoked device"
        ));
    }
    let dns_name = json["Self"]["DNSName"].as_str().unwrap_or_default();
    if !dns_name.starts_with(&format!("{}.", c.hostname)) {
        return State::Invalid(format!(
            "Tailscale DNS name {dns_name} does not match {}; resolve the name conflict before replacing this identity",
            c.hostname
        ));
    }
    let has_tag = json["Self"]["Tags"]
        .as_array()
        .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some(c.tag.as_str())));
    if has_tag {
        State::Ready
    } else {
        State::Invalid(format!("Tailscale identity lacks required tag {}", c.tag))
    }
}

fn tailscale_up(cmd: &mut Command, c: &Credential, timeout: &str) {
    cmd.args([
        "up",
        &format!("--timeout={timeout}"),
        &format!("--hostname={}", c.hostname),
        &format!("--advertise-tags={}", c.tag),
        "--accept-routes=false",
        &format!("--accept-dns={}", c.accept_dns),
        &format!("--ssh={}", c.tailscale_ssh),
        &format!("--netfilter-mode={}", c.netfilter_mode),
    ]);
}

fn enroll(c: &Credential) -> Result<(), String> {
    if matches!(c.kind, Kind::Borg) {
        return enroll_borg(c);
    }
    let mut cmd = command(c);
    match c.kind {
        Kind::Tailscale => {
            tailscale_up(&mut cmd, c, "15m");
        }
        Kind::Codex => {
            cmd.args(["login", "--device-auth"]);
        }
        Kind::Github => {
            cmd.args([
                "auth",
                "login",
                "--hostname",
                "github.com",
                "--git-protocol",
                "https",
                "--web",
            ]);
        }
        Kind::IncusTest => {
            let endpoint = incus_endpoint(c)?;
            cmd.args(["remote", "add", &c.remote, &endpoint, "--project", "test"]);
        }
        Kind::Borg => unreachable!(),
    }
    if cmd
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| e.to_string())?
        .success()
    {
        Ok(())
    } else {
        Err(format!("{} enrollment failed", c.name))
    }
}

fn terminal() -> bool {
    unsafe { libc::isatty(libc::STDIN_FILENO) == 1 && libc::isatty(libc::STDOUT_FILENO) == 1 }
}

fn enroll_borg(c: &Credential) -> Result<(), String> {
    if matches!(verify_borg(&borg(c))?, State::Ready) {
        let repository =
            fs::read_to_string(c.state_dir.join("repository")).map_err(|e| e.to_string())?;
        borg_recovery(&borg(c), repository.trim_end())?;
        println!("Borg repository is already enrolled and reachable.");
        return Ok(());
    }
    let material = verify_borg_material(&borg(c))?;
    if let State::Invalid(error) = &material {
        return Err(error.clone());
    }
    let choice = prompt("Borg repository: [n]ew or [e]xisting? ")?;
    let new_repository = match choice.as_str() {
        "n" | "new" => true,
        "e" | "existing" => false,
        _ => return Err("choose n or e; no Borg files were changed".into()),
    };
    if matches!(material, State::Missing) {
        let secret = if new_repository {
            let mut random = [0u8; 48];
            File::open("/dev/urandom")
                .and_then(|mut file| file.read_exact(&mut random))
                .map_err(|e| e.to_string())?;
            random
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        } else {
            read_secret_tty("Existing Borg passphrase: ")?
        };
        write_borg(c, &secret)?;
    } else {
        println!("Reusing the existing Borg passphrase and SSH key.");
    }
    let public =
        fs::read_to_string(c.state_dir.join("append-only-key.pub")).map_err(|e| e.to_string())?;
    println!(
        "Add this public key in BorgBase and assign it to the repository with append-only access:\n{}",
        public.trim_end()
    );
    if prompt("Type ready after creating the BorgBase repository and assigning this key: ")?
        != "ready"
    {
        return Err("BorgBase repository assignment was not confirmed".into());
    }
    let saved = c.state_dir.join("repository");
    let repository = if private_file(&saved)? {
        fs::read_to_string(&saved)
            .map_err(|e| e.to_string())?
            .trim_end()
            .to_owned()
    } else {
        prompt("Borg repository URL (ssh://USER@HOST/./repo): ")?
    };
    let host = borg_host(&repository)?;
    pin_borg_host(c, host)?;
    if !borg_output(&borg(c), &["--version"])?
        .trim()
        .starts_with("borg 1.")
    {
        return Err("Borg enrollment requires Borg 1.x".into());
    }
    if new_repository && borg_output(&borg(c), &["info", "--json", &repository]).is_err() {
        borg_output(
            &borg(c),
            &["init", "--encryption=repokey-blake2", &repository],
        )?;
    }
    borg_recovery(&borg(c), &repository)?;
    if !private_file(&saved)? {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&saved)
            .map_err(|e| e.to_string())?;
        writeln!(file, "{repository}").map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        File::open(&c.state_dir)
            .and_then(|file| file.sync_all())
            .map_err(|e| e.to_string())?;
    }
    println!("Borg enrollment complete. The repository URL is stored in the persistent credential directory. Run backup-guests recovery-export later in a private terminal for the 1Password record.");
    Ok(())
}

fn prompt(label: &str) -> Result<String, String> {
    print!("{label}");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    let count = std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if count == 0 {
        return Err("terminal input closed during enrollment".into());
    }
    Ok(answer.trim().to_owned())
}

fn pin_borg_host(c: &Credential, host: &str) -> Result<(), String> {
    let scanner = c.binary.with_file_name("ssh-keyscan");
    let scan = Command::new(scanner)
        .args(["-T", "10", "-t", "rsa", host])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !scan.status.success() {
        return Err("BorgBase SSH host-key scan failed".into());
    }
    let scan = String::from_utf8(scan.stdout).map_err(|e| e.to_string())?;
    let keys: std::collections::BTreeSet<_> = scan
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect();
    if keys.len() != 1 {
        return Err("BorgBase returned no unique RSA host key".into());
    }
    let key = *keys.iter().next().ok_or("missing BorgBase host key")?;
    let fields: Vec<_> = key.split_whitespace().collect();
    if fields.len() != 3 || fields[0] != host || fields[1] != "ssh-rsa" {
        return Err("unexpected BorgBase SSH host-key response".into());
    }
    let mut fingerprint_command = Command::new(&c.binary);
    fingerprint_command
        .args(["-lf", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut fingerprint_process = fingerprint_command.spawn().map_err(|e| e.to_string())?;
    fingerprint_process
        .stdin
        .take()
        .ok_or("SSH fingerprint input unavailable")?
        .write_all(format!("{key}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let fingerprint_result = fingerprint_process
        .wait_with_output()
        .map_err(|e| e.to_string())?;
    if !fingerprint_result.status.success() {
        return Err("could not compute BorgBase SSH host-key fingerprint".into());
    }
    let fingerprint_output =
        String::from_utf8(fingerprint_result.stdout).map_err(|e| e.to_string())?;
    let fingerprint = fingerprint_output
        .split_whitespace()
        .nth(1)
        .ok_or("missing SSH fingerprint")?;
    if !fingerprint.starts_with("SHA256:") {
        return Err("expected a SHA256 SSH host-key fingerprint".into());
    }
    println!("Observed {host} RSA host-key fingerprint: {fingerprint}");
    let expected = prompt("Type the fingerprint shown for this repository in BorgBase: ")?;
    if expected != fingerprint {
        return Err("BorgBase host-key fingerprint mismatch; nothing was pinned".into());
    }
    let path = c.state_dir.join("known-hosts");
    if private_file(&path)? {
        if fs::read_to_string(&path)
            .map_err(|e| e.to_string())?
            .trim_end()
            != key
        {
            return Err("pinned BorgBase SSH host key differs; inspect before retrying".into());
        }
    } else {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| e.to_string())?;
        writeln!(file, "{key}").map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn write_borg(c: &Credential, secret: &str) -> Result<(), String> {
    if secret.is_empty() || secret.len() > 4096 || secret.contains(['\n', '\r']) {
        return Err("invalid Borg passphrase".into());
    }
    for file in ["passphrase", "append-only-key", "append-only-key.pub"] {
        if fs::symlink_metadata(c.state_dir.join(file)).is_ok() {
            return Err("Borg files already exist; inspect them before retrying".into());
        }
    }
    let passphrase = c.state_dir.join("passphrase");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&passphrase)
        .map_err(|e| e.to_string())?;
    writeln!(file, "{secret}").map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    let path = c.state_dir.join("append-only-key");
    let result = Command::new(&c.binary)
        .args([
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            &format!("{}-borg-append-only", c.name),
            "-f",
        ])
        .arg(&path)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if !result.success() {
        return Err("Borg append-only SSH key generation failed; inspect partial files".into());
    }
    File::open(&c.state_dir)
        .and_then(|file| file.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn read_secret_tty(prompt: &str) -> Result<String, String> {
    let mut tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|e| e.to_string())?;
    let fd = std::os::fd::AsRawFd::as_raw_fd(&tty);
    let mut old = unsafe { std::mem::zeroed::<libc::termios>() };
    if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
        return Err("cannot read terminal settings".into());
    }
    let mut hidden = old;
    hidden.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &hidden) } != 0 {
        return Err("cannot hide terminal input".into());
    }
    struct Restore(i32, libc::termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(self.0, libc::TCSANOW, &self.1);
            }
        }
    }
    let restore = Restore(fd, old);
    tty.write_all(prompt.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut value = Vec::new();
    loop {
        let mut byte = [0];
        tty.read_exact(&mut byte).map_err(|e| e.to_string())?;
        if byte[0] == b'\n' {
            break;
        }
        if value.len() >= 4096 {
            return Err("passphrase too long".into());
        }
        value.push(byte[0]);
    }
    drop(restore);
    println!();
    String::from_utf8(value).map_err(|_| "passphrase must be UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_endpoint_uses_own_tailnet_name() {
        assert_eq!(
            peer_endpoint("incus-lab", "t3-disposable.example.ts.net.").unwrap(),
            "https://incus-lab.example.ts.net:443"
        );
        assert!(peer_endpoint("-bad", "t3-disposable.example.ts.net.").is_err());
        assert!(peer_endpoint("incus-lab", "t3-disposable.example.com.").is_err());
    }

    #[test]
    fn borg_repository_url_is_restricted_and_extracts_host() {
        assert_eq!(
            borg_host("ssh://backup@backup.example.test/./repo").unwrap(),
            "backup.example.test"
        );
        for url in [
            "ssh://host/./repo",
            "ssh://user@host:2222/./repo",
            "ssh://user@host/./repo/other",
            "ssh://user@host/./repo;touch",
            "ssh://user@host/./",
            "ssh://user@-host/./repo",
        ] {
            assert!(borg_host(url).is_err(), "accepted {url}");
        }
    }

    #[test]
    fn borg_generation_is_private_and_refuses_replacement() {
        let path = std::env::temp_dir().join(format!(
            "borg-enroll-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        let mut c = incus_manifest().credentials.remove(0);
        c.kind = Kind::Borg;
        c.name = "borg".into();
        c.binary = "ssh-keygen".into();
        c.state_dir = path.clone();
        write_borg(&c, "existing-repository-passphrase").unwrap();
        assert_eq!(
            fs::read_to_string(path.join("passphrase")).unwrap().trim(),
            "existing-repository-passphrase"
        );
        for file in ["passphrase", "append-only-key"] {
            assert_eq!(
                fs::metadata(path.join(file)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(write_borg(&c, "new-passphrase").is_err());
        fs::remove_dir_all(path).unwrap();
    }

    fn incus_manifest() -> Manifest {
        Manifest {
            identity: Persistence {
                identity_client: None,
                persistence_source: None,
                secondary: false,
                project: "test".into(),
                service: "agent-test".into(),
                instance_type: "container".into(),
            },
            credentials: vec![Credential {
                name: "incus-test".into(),
                kind: Kind::IncusTest,
                binary: "/nix/store/client/bin/incus".into(),
                state_dir: "/var/lib/agent/.config/incus".into(),
                user: None,
                tailscale_ssh: false,
                accept_dns: true,
                netfilter_mode: "on".into(),
                git_credential_helper: false,
                uid: 33773,
                gid: 33773,
                home: "/var/lib/agent".into(),
                hostname: String::new(),
                tag: String::new(),
                remote: "lab-test".into(),
                endpoint: "https://incus-lab.example.ts.net:443".into(),
            }],
        }
    }

    #[test]
    fn tailscale_machine_key_does_not_imply_enrollment() {
        let mut c = incus_manifest().credentials.remove(0);
        c.hostname = "host".into();
        c.tag = "tag:incus-host".into();
        assert!(matches!(
            tailscale_state(&serde_json::json!({"BackendState":"NeedsLogin"}), &c),
            State::Missing
        ));
        let mut ready = serde_json::json!({"BackendState":"Running","Self":{"Online":true,"DNSName":"host.example.ts.net.","Tags":["tag:incus-host"]}});
        assert!(matches!(tailscale_state(&ready, &c), State::Ready));
        ready["Self"]["DNSName"] = serde_json::json!("host-1.example.ts.net.");
        assert!(
            matches!(tailscale_state(&ready, &c), State::Invalid(reason) if reason.contains("name conflict"))
        );
        ready["Self"]["DNSName"] = serde_json::json!("host.example.ts.net.");
        ready["Self"]["Online"] = serde_json::json!(false);
        assert!(
            matches!(tailscale_state(&ready, &c), State::Invalid(reason) if reason.contains("offline"))
        );
        ready["Self"]["Online"] = serde_json::json!(true);
        ready["Self"]["Tags"] = serde_json::json!(["tag:t3"]);
        assert!(
            matches!(tailscale_state(&ready, &c), State::Invalid(reason) if reason.contains("required tag"))
        );
    }

    #[test]
    fn runtime_identity_is_strict_and_instance_specific() {
        for (project, name) in [("test", "t3-work"), ("prod", "t3-personal")] {
            assert_eq!(
                parse_identity(&format!("#cloud-config\nlocal-hostname: {name}\n"), project)
                    .unwrap(),
                (project.into(), name.into())
            );
        }
        for project in ["", "default", "production", "test\nprod"] {
            assert!(parse_identity("local-hostname: t3-work", project).is_err());
        }
        for metadata in [
            "",
            "local-hostname: ../escape",
            "local-hostname: name;cmd",
            "local-hostname: -bad",
            "local-hostname: bad-",
            "local-hostname: one\nlocal-hostname: two",
        ] {
            assert!(parse_identity(metadata, "test").is_err());
        }
    }

    #[test]
    fn rejects_unknown_project_and_unrestricted_incus_endpoint() {
        let mut manifest = incus_manifest();
        assert!(validate_manifest(&manifest).is_ok());
        manifest.identity.project = "default".into();
        assert!(validate_manifest(&manifest).is_err());
        manifest.identity.project = "test".into();
        manifest.credentials[0].endpoint = "http://incus-lab.example.ts.net:8443".into();
        assert!(validate_manifest(&manifest).is_err());
    }

    #[test]
    fn host_requires_source_and_no_guest_identity() {
        let mut m = incus_manifest();
        m.identity.instance_type = "host".into();
        assert!(validate_manifest(&m).is_err());
        m.identity.project.clear();
        m.identity.persistence_source = Some("fast/host/persist".into());
        assert!(validate_manifest(&m).is_ok());
        m.identity.identity_client = Some("/bin/curl".into());
        assert!(validate_manifest(&m).is_err());
    }

    #[test]
    fn nested_mounts_cannot_hide_state_redirection() {
        let info = "1 0 0:1 / /persist rw - zfs fast/host/persist rw\n2 0 0:1 /home/admin /home/admin rw - zfs fast/host/persist rw\n3 2 0:2 / /home/admin/.config/gh rw - tmpfs tmpfs rw\n";
        assert_eq!(
            parse_mount(info, Path::new("/home/admin/.config/gh"), false)
                .unwrap()
                .source,
            "tmpfs"
        );
        assert_eq!(
            parse_mount(info, Path::new("/home/admin/.config/other"), false)
                .unwrap()
                .source,
            "fast/host/persist"
        );
        let escaped = "4 1 0:3 /with\\040space /home/admin/.config/gh rw - tmpfs foreign rw\n";
        assert_eq!(
            parse_mount(escaped, Path::new("/home/admin/.config/gh"), false)
                .unwrap()
                .source,
            "foreign"
        );
        assert!(parse_mount(info, Path::new("/persist/missing"), true).is_none());
    }

    #[test]
    fn rejects_duplicate_credential_names() {
        let mut manifest = incus_manifest();
        manifest
            .credentials
            .push(incus_manifest().credentials.remove(0));
        assert!(validate_manifest(&manifest).is_err());
    }
}
