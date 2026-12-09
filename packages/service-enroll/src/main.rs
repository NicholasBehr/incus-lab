use serde::Deserialize;
use std::env;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MANIFEST: &str = "/etc/service-enrollment.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    identity_client: Option<PathBuf>,
    #[serde(default)]
    persistence_source: Option<String>,
    #[serde(default)]
    secondary: bool,
    project: String,
    service: String,
    instance_type: String,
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
}

#[derive(Debug)]
enum State {
    Ready,
    Missing,
    Invalid(String),
}

fn main() {
    if let Err(error) = run() {
        eprintln!("service-enroll: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let action = args.next().ok_or(
        "usage: service-enroll <list|status|enroll|identity|initialize|prepare|resume> [name]",
    )?;
    let selected = args.next();
    if args.next().is_some()
        || !matches!(
            action.as_str(),
            "list" | "status" | "enroll" | "identity" | "initialize" | "prepare" | "resume"
        )
    {
        return Err(
            "usage: service-enroll <list|status|enroll|identity|initialize|prepare|resume> [name]"
                .into(),
        );
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err("run as root through the operator's host-local Incus console".into());
    }
    let manifest = load_manifest()?;
    if action == "identity" {
        if selected.is_some() {
            return Err("identity takes no arguments".into());
        }
        println!(
            "{}",
            serde_json::json!({"project": manifest.project, "name": manifest.service})
        );
        return Ok(());
    }
    if action == "initialize" {
        if selected.is_some() || manifest.instance_type == "host" {
            return Err("initialize takes no arguments and is guest-only".into());
        }
        for role in if manifest.secondary {
            vec!["persist", "persist-data"]
        } else {
            vec!["persist"]
        } {
            let path = PathBuf::from(format!("/{role}"));
            let mount = mount_for(&path, true)?;
            if fs::canonicalize(&path).map_err(|e| e.to_string())? != path
                || (manifest.instance_type == "virtual-machine" && mount.fs_type != "virtiofs")
                || !empty_directory_tree(&path)?
            {
                return Err(format!(
                    "{role}: initialization requires a correctly mounted volume containing only empty directories"
                ));
            }
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path.join(".incus-service-volume"))
                .map_err(|e| e.to_string())?;
            writeln!(
                f,
                "{}:{}:{role}:{}-{role}",
                manifest.project, manifest.service, manifest.service
            )
            .map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
            fs::File::open(path)
                .and_then(|f| f.sync_all())
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    check_mount(&manifest)?;
    if action == "prepare" {
        if selected.is_some() {
            return Err("prepare takes no arguments".into());
        }
        if manifest.identity_client.is_some()
            && unsafe {
                libc::sethostname(
                    manifest.service.as_ptr().cast(),
                    manifest.service.len() as _,
                )
            } != 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        return Ok(());
    }
    if action == "resume" {
        let c = manifest
            .credentials
            .iter()
            .find(|c| Some(&c.name) == selected.as_ref())
            .ok_or("resume requires a declared Tailscale credential")?;
        if !matches!(c.kind, Kind::Tailscale) {
            return Err("only Tailscale can resume".into());
        }
        check_state_dir(c)?;
        if !c.state_dir.join("tailscaled.state").is_file() {
            return Err("Tailscale is not enrolled".into());
        }
        let mut cmd = command(c);
        tailscale_up(&mut cmd, c, "30s");
        if !cmd
            .stdin(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?
            .success()
            || !matches!(verify(c)?, State::Ready)
        {
            return Err("Tailscale identity did not resume".into());
        }
        return Ok(());
    }

    let chosen: Vec<&Credential> = match selected {
        Some(ref name) => vec![manifest
            .credentials
            .iter()
            .find(|c| &c.name == name)
            .ok_or_else(|| format!("undeclared credential: {name}"))?],
        None if action == "enroll" => return Err("enroll requires a credential name".into()),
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
        if action == "enroll" && matches!(state, State::Missing) {
            if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1
                || unsafe { libc::isatty(libc::STDOUT_FILENO) } != 1
            {
                return Err(
                    "enrollment needs an interactive terminal; never pass tokens in arguments"
                        .into(),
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

fn guest_value(client: &Path, endpoint: &str) -> Result<String, String> {
    let result = Command::new(client)
        .env_clear()
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--max-time",
            "5",
            "--max-filesize",
            "65536",
            "--noproxy",
            "*",
            "--unix-socket",
            "/dev/incus/sock",
            &format!("http://localhost/1.0/{endpoint}"),
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!("Incus guest metadata unavailable: {endpoint}"));
    }
    String::from_utf8(result.stdout).map_err(|_| "non-UTF-8 Incus metadata".into())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.as_bytes()[0].is_ascii_lowercase()
        && name.as_bytes()[name.len() - 1].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn parse_identity(metadata: &str, project: &str) -> Result<(String, String), String> {
    let names: Vec<_> = metadata
        .lines()
        .filter_map(|line| line.strip_prefix("local-hostname:"))
        .collect();
    if names.len() != 1
        || !valid_name(names[0].trim())
        || !matches!(project.trim(), "prod" | "test")
    {
        return Err(
            "Incus identity requires one valid hostname and user.service.project=prod or test"
                .into(),
        );
    }
    Ok((project.trim().into(), names[0].trim().into()))
}

fn load_manifest() -> Result<Manifest, String> {
    let mut m: Manifest = serde_json::from_slice(&fs::read(MANIFEST).map_err(|e| e.to_string())?)
        .map_err(|e| format!("invalid manifest: {e}"))?;
    if let Some(client) = &m.identity_client {
        if !client.is_absolute() || !m.project.is_empty() || !m.service.is_empty() {
            return Err("runtime identity cannot be combined with a baked-in identity".into());
        }
        let (project, name) = parse_identity(
            &guest_value(client, "meta-data")?,
            &guest_value(client, "config/user.service.project")?,
        )?;
        m.project = project;
        m.service = name;
        for c in &mut m.credentials {
            if matches!(c.kind, Kind::Tailscale) {
                c.hostname.clone_from(&m.service);
            }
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
    let host = m.instance_type == "host";
    if (host
        && (!m.project.is_empty()
            || m.identity_client.is_some()
            || m.secondary
            || m.persistence_source.as_ref().is_none_or(|s| s.is_empty())))
        || (!host
            && (!matches!(m.project.as_str(), "prod" | "test")
                || m.persistence_source.is_some()
                || !matches!(m.instance_type.as_str(), "container" | "virtual-machine")))
        || !valid_name(&m.service)
    {
        return Err("invalid service identity in manifest".into());
    }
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
                    && c.endpoint.starts_with("https://")
                    && c.endpoint.ends_with(":443") => {}
            _ => return Err(format!("invalid {} provider settings", c.name)),
        }
    }
    Ok(())
}

#[derive(Debug)]
struct Mount {
    device: String,
    fs_type: String,
    root: PathBuf,
    source: String,
    path: PathBuf,
}

fn mount_for(path: &Path, exact: bool) -> Result<Mount, String> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").map_err(|e| e.to_string())?;
    parse_mount(&mountinfo, path, exact).ok_or_else(|| format!("no mount for {}", path.display()))
}

fn unescape_mount(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn parse_mount(info: &str, path: &Path, exact: bool) -> Option<Mount> {
    info.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let fields: Vec<_> = left.split_whitespace().collect();
            let after: Vec<_> = right.split_whitespace().collect();
            if fields.len() < 5 || after.len() < 2 {
                return None;
            }
            let mount_path = unescape_mount(fields[4]);
            let mounted = Path::new(&mount_path);
            if (exact && mounted != path) || (!exact && !path.starts_with(mounted)) {
                return None;
            }
            Some(Mount {
                device: fields[2].into(),
                fs_type: after[0].into(),
                root: unescape_mount(fields[3]).into(),
                source: unescape_mount(after[1]),
                path: mounted.into(),
            })
        })
        .max_by_key(|m| m.path.components().count())
}

// Impermanence creates bootstrap directories even while the marker guard blocks
// startup. Permit those directories, but never adopt files, links or different filesystems.
fn empty_directory_tree(root: &Path) -> Result<bool, String> {
    let device = fs::symlink_metadata(root).map_err(|e| e.to_string())?.dev();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if !metadata.is_dir() || metadata.dev() != device {
                return Ok(false);
            }
            pending.push(path);
        }
    }
    Ok(true)
}

fn check_mount(m: &Manifest) -> Result<(), String> {
    check_volume(m, "persist")?;
    if m.secondary {
        check_volume(m, "persist-data")?;
    }
    Ok(())
}

fn check_volume(m: &Manifest, role: &str) -> Result<(), String> {
    let mount_path = format!("/{role}");
    let path = Path::new(&mount_path);
    if fs::symlink_metadata(path)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("/persist must not be a symlink".into());
    }
    let mount = mount_for(path, true)?;
    if m.instance_type == "host" {
        let expected = m
            .persistence_source
            .as_ref()
            .ok_or("missing host persistence source")?;
        let same_source = mount.source == *expected
            || (expected.starts_with("/dev/")
                && fs::canonicalize(expected)
                    .ok()
                    .zip(fs::canonicalize(&mount.source).ok())
                    .is_some_and(|(a, b)| a == b));
        if !same_source || mount.root != Path::new("/") {
            return Err("host /persist is not the declared filesystem".into());
        }
        return Ok(());
    }
    if m.instance_type == "virtual-machine" && mount.fs_type != "virtiofs" {
        return Err("VM /persist is not VirtioFS".into());
    }
    let marker = path.join(".incus-service-volume");
    if fs::symlink_metadata(&marker)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("persistence marker must not be a symlink".into());
    }
    let expected = format!("{}:{}:{role}:{}-{role}", m.project, m.service, m.service);
    let actual = fs::read_to_string(marker).map_err(|e| e.to_string())?;
    if actual.trim_end_matches('\n') != expected {
        return Err("wrong persistence volume marker".into());
    }
    Ok(())
}

fn check_state_dir(c: &Credential) -> Result<(), String> {
    let metadata = fs::symlink_metadata(&c.state_dir).map_err(|e| format!("{}: {e}", c.name))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || fs::canonicalize(&c.state_dir).map_err(|e| e.to_string())? != c.state_dir
        || metadata.uid() != c.uid
        || metadata.gid() != c.gid
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(format!(
            "{}: state directory has wrong type, owner, or mode",
            c.name
        ));
    }
    let state_mount = mount_for(&c.state_dir, false)?;
    let persist_mount = mount_for(Path::new("/persist"), true)?;
    if state_mount.device != persist_mount.device
        || state_mount.fs_type != persist_mount.fs_type
        || state_mount.source != persist_mount.source
        || !state_mount.root.starts_with(&persist_mount.root)
    {
        return Err(format!("{}: state directory is not on /persist", c.name));
    }
    Ok(())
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
    }
    cmd
}

fn output(mut cmd: Command) -> Result<Output, String> {
    cmd.stdin(Stdio::null()).output().map_err(|e| e.to_string())
}

fn verify(c: &Credential) -> Result<State, String> {
    let mut cmd = command(c);
    match c.kind {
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
            let expected = format!("{},{}", c.remote, c.endpoint);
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
    let dns_name = json["Self"]["DNSName"].as_str().unwrap_or_default();
    let has_tag = json["Self"]["Tags"]
        .as_array()
        .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some(c.tag.as_str())));
    if json["BackendState"] == "Running"
        && json["Self"]["Online"] == true
        && dns_name.starts_with(&format!("{}.", c.hostname))
        && has_tag
    {
        State::Ready
    } else {
        State::Invalid("Tailscale identity, tag, or connectivity is incorrect".into())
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
            cmd.args(["remote", "add", &c.remote, &c.endpoint, "--project", "test"]);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn incus_manifest() -> Manifest {
        Manifest {
            identity_client: None,
            persistence_source: None,
            secondary: false,
            project: "test".into(),
            service: "agent-test".into(),
            instance_type: "container".into(),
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
        ready["Self"]["Tags"] = serde_json::json!(["tag:t3"]);
        assert!(matches!(tailscale_state(&ready, &c), State::Invalid(_)));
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
        manifest.project = "default".into();
        assert!(validate_manifest(&manifest).is_err());
        manifest.project = "test".into();
        manifest.credentials[0].endpoint = "http://incus-lab.example.ts.net:8443".into();
        assert!(validate_manifest(&manifest).is_err());
    }

    #[test]
    fn host_requires_source_and_no_guest_identity() {
        let mut m = incus_manifest();
        m.instance_type = "host".into();
        assert!(validate_manifest(&m).is_err());
        m.project.clear();
        m.persistence_source = Some("fast/host/persist".into());
        assert!(validate_manifest(&m).is_ok());
        m.identity_client = Some("/bin/curl".into());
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
