use serde::Deserialize;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Persistence {
    #[serde(default)]
    pub identity_client: Option<PathBuf>,
    #[serde(default)]
    pub persistence_source: Option<String>,
    #[serde(default)]
    pub secondary: bool,
    pub project: String,
    pub service: String,
    pub instance_type: String,
}

pub fn guest_value(client: &Path, endpoint: &str) -> Result<String, String> {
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

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.as_bytes()[0].is_ascii_lowercase()
        && name.as_bytes()[name.len() - 1].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn parse_identity(metadata: &str, project: &str) -> Result<(String, String), String> {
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

pub fn mount_for(path: &Path, exact: bool) -> Result<Mount, String> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").map_err(|e| e.to_string())?;
    parse_mount(&mountinfo, path, exact).ok_or_else(|| format!("no mount for {}", path.display()))
}

pub fn unescape_mount(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

pub fn parse_mount(info: &str, path: &Path, exact: bool) -> Option<Mount> {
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

pub fn empty_directory_tree(root: &Path) -> Result<bool, String> {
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

pub fn check_mount(m: &Persistence) -> Result<(), String> {
    check_volume(m, "persist")?;
    if m.secondary {
        check_volume(m, "persist-data")?;
    }
    Ok(())
}

pub fn check_volume(m: &Persistence, role: &str) -> Result<(), String> {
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

#[derive(Debug)]
pub struct Mount {
    pub device: String,
    pub fs_type: String,
    pub root: PathBuf,
    pub source: String,
    pub path: PathBuf,
}

impl Persistence {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut value: Self = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("invalid persistence declaration: {e}"))?;
        value.resolve()?;
        Ok(value)
    }

    pub fn resolve(&mut self) -> Result<(), String> {
        if let Some(client) = &self.identity_client {
            if !client.is_absolute() || !self.project.is_empty() || !self.service.is_empty() {
                return Err("Incus identity cannot be combined with a baked-in identity".into());
            }
            let (project, service) = parse_identity(
                &guest_value(client, "meta-data")?,
                &guest_value(client, "config/user.service.project")?,
            )?;
            self.project = project;
            self.service = service;
        }
        self.validate()
    }

    pub fn validate(&self) -> Result<(), String> {
        let host = self.instance_type == "host";
        if (host
            && (!self.project.is_empty()
                || self.identity_client.is_some()
                || self.secondary
                || self
                    .persistence_source
                    .as_ref()
                    .is_none_or(|s| s.is_empty())))
            || (!host
                && (!matches!(self.project.as_str(), "prod" | "test")
                    || self.persistence_source.is_some()
                    || !matches!(self.instance_type.as_str(), "container" | "virtual-machine")))
            || !valid_name(&self.service)
        {
            return Err("invalid service identity in persistence declaration".into());
        }
        Ok(())
    }

    pub fn roles(&self) -> Vec<&'static str> {
        if self.secondary {
            vec!["persist", "persist-data"]
        } else {
            vec!["persist"]
        }
    }
}

pub fn check_state_directory(path: &Path, uid: u32, gid: u32) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_dir()
        || fs::canonicalize(path).map_err(|e| e.to_string())? != path
        || metadata.uid() != uid
        || metadata.gid() != gid
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err("state directory has wrong type, owner, or mode".into());
    }
    let state = mount_for(path, false)?;
    let persist = mount_for(Path::new("/persist"), true)?;
    if state.device != persist.device
        || state.fs_type != persist.fs_type
        || state.source != persist.source
        || !state.root.starts_with(&persist.root)
    {
        return Err("state directory is not on /persist".into());
    }
    Ok(())
}
