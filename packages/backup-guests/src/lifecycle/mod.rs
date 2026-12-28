//! Shared Incus storage, service identity and lifecycle checks for deployment and restore.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod data;
mod isolation;
mod quota;
mod render;
pub mod restore;
pub mod storage;
pub mod trial;
pub mod upgrade;
use storage::{Recovery, StoragePlan, Volume};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub repository: String,
    pub checkout: PathBuf,
    pub fetch_user: String,
    capabilities: Option<Capabilities>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Capabilities {
    pools: BTreeSet<String>,
    profiles: BTreeSet<String>,
    virtual_machines: bool,
    render: bool,
    nesting: bool,
}
impl Capabilities {
    fn check(&self, spec: &Spec) -> Result<()> {
        require(
            self.virtual_machines || spec.instance_type == "container",
            "host supports containers only",
        )?;
        require(
            self.render || !spec.intel_render,
            "host lacks Intel render device",
        )?;
        require(self.nesting || !spec.nesting, "host does not allow nesting")?;
        require(
            self.profiles.contains(&spec.profile),
            &format!("host lacks profile {}", spec.profile),
        )?;
        require(
            spec.unbacked_data
                .as_ref()
                .is_none_or(|v| self.pools.contains(&v.pool)),
            "host lacks requested data pool",
        )?;
        for volume in spec.volumes.values() {
            require(
                self.pools.contains(&volume.pool),
                &format!("host lacks pool {}", volume.pool),
            )?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub schema: u32,
    #[serde(default, skip_serializing_if = "upgrade::Policy::is_manual")]
    pub upgrade: upgrade::Policy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upgrade_via: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::policy::Policy>,
    pub instance_type: String,
    pub profile: String,
    pub root_size: String,
    pub volumes: BTreeMap<String, Volume>,
    pub nesting: bool,
    #[serde(default)]
    pub intel_render: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unbacked_data: Option<data::Unbacked>,
    pub cpu: String,
    pub memory: String,
    pub health: Vec<Vec<String>>,
}
impl Spec {
    pub fn volumes(&self) -> Vec<(&str, &str)> {
        self.volumes
            .iter()
            .map(|(role, volume)| (role.as_str(), volume.size.as_str()))
            .collect()
    }
}
use crate::local::BackupSource;
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceChange {
    pub resource: String,
    pub before: String,
    pub after: String,
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourcePlan {
    source: BackupSource,
    target: String,
    changes: Vec<ResourceChange>,
}
// Incus may return byte values or human-readable decimal/binary sizes. Reject
// percentages, fractional sizes and unknown units rather than guess at shrinkage.
fn bytes(value: &str) -> Result<u64> {
    let end = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let number: u64 = value[..end].parse()?;
    let multiplier = match &value[end..] {
        "" | "B" => 1,
        "kB" | "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => {
            return Err(
                format!("unsupported size {value:?}; use integer bytes or SI/IEC units").into(),
            )
        }
    };
    number
        .checked_mul(multiplier)
        .ok_or_else(|| "size overflow".into())
}
fn resource_change(resource: &str, before: &str, after: &str) -> Result<Option<ResourceChange>> {
    let same = if resource == "limits.cpu" {
        require(
            after.parse::<u32>().is_ok_and(|n| n > 0),
            "CPU target must be a positive count",
        )?;
        require(
            before.is_empty() || before.parse::<u32>().is_ok_and(|n| n > 0),
            "CPU pinning cannot be reconciled automatically",
        )?;
        before == after
    } else {
        let target = bytes(after)?;
        require(target > 0, "resource target must be positive")?;
        let current = if before.is_empty() { 0 } else { bytes(before)? };
        if resource != "limits.memory" {
            require(
                current > 0,
                "storage has no explicit positive quota; set one explicitly before rotation",
            )?;
            require(target >= current, &format!("storage shrink refused for {resource}: {before} -> {after}; use a separate migration"))?;
        }
        current == target
    };
    Ok((!same).then(|| ResourceChange {
        resource: resource.into(),
        before: before.into(),
        after: after.into(),
    }))
}
fn resource_plan(
    project: &str,
    _name: &str,
    target: &str,
    spec: &Spec,
    old: &Value,
) -> Result<ResourcePlan> {
    let mut changes = Vec::new();
    let mut add = |resource: &str, before: &Value, after: &str| -> Result<()> {
        if let Some(change) = resource_change(resource, before.as_str().unwrap_or(""), after)? {
            changes.push(change);
        }
        Ok(())
    };
    add(
        "limits.cpu",
        &old["expanded_config"]["limits.cpu"],
        &spec.cpu,
    )?;
    add(
        "limits.memory",
        &old["expanded_config"]["limits.memory"],
        &spec.memory,
    )?;
    add(
        "root",
        &old["expanded_devices"]["root"]["size"],
        &spec.root_size,
    )?;
    let plan = ResourcePlan {
        source: BackupSource::read(old)?,
        target: target.into(),
        changes,
    };
    check_capacity(project, &plan)?;
    Ok(plan)
}
fn check_capacity(project: &str, plan: &ResourcePlan) -> Result<()> {
    let growth = plan
        .changes
        .iter()
        .filter(|c| !c.resource.starts_with("limits."))
        .try_fold(0u64, |total, c| -> Result<u64> {
            total
                .checked_add(bytes(&c.after)? - bytes(&c.before)?)
                .ok_or_else(|| "storage growth overflow".into())
        })?;
    if growth > 0 {
        let resources = query(project, "storage-pools/fast/resources")?;
        let space = &resources["space"];
        let free = space["total"]
            .as_u64()
            .and_then(|total| {
                space["used"]
                    .as_u64()
                    .and_then(|used| total.checked_sub(used))
            })
            .ok_or("cannot determine fast pool free space")?;
        require(
            growth <= free,
            "fast pool lacks free capacity for the requested quota increases",
        )?;
    }
    Ok(())
}
fn confirm_operation(plan: &StoragePlan, yes: bool) -> Result<()> {
    if plan.operation != "rollback"
        && !plan.changed()
        && plan.resources.as_ref().is_none_or(|p| p.changes.is_empty())
    {
        return Ok(());
    }
    confirm_changes(
        &plan.confirmation_summary()?,
        if plan.operation == "rollback" {
            "restore"
        } else {
            &plan.operation
        },
        yes,
    )
}
pub fn confirm_changes(summary: &str, action: &str, yes: bool) -> Result<()> {
    eprint!("{summary}");
    if yes {
        return Ok(());
    }
    require(
        io::stdin().is_terminal(),
        "deployment changes need a terminal; use --yes-resources for upgrade or --yes-data-loss for restore/remove to approve explicitly",
    )?;
    eprint!("Apply these changes and {action}? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    require(
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        "operation declined; no backup or resource changes started",
    )
}
// Keep intent and read-back confirmation in the existing durable lifecycle
// marker. A crash between the API call and read-back leaves an explicit intent.
pub fn record_resource(change: &ResourceChange, phase: &str) -> Result<()> {
    let path = Path::new("/var/lib/incus-backup/journals/.lifecycle");
    let mut record: Value = serde_json::from_slice(&fs::read(path)?)?;
    require(
        record["id"].as_str().is_some(),
        "missing lifecycle operation ID",
    )?;
    if record.get("resource_changes").is_none() {
        record["resource_changes"] = json!([]);
    }
    record["resource_changes"]
        .as_array_mut()
        .ok_or("invalid resource journal")?
        .push(json!({"change": change, "phase": phase}));
    // Keep incomplete writes outside the backup-journal directory, whose other
    // entries are interpreted as backup records during recovery discovery.
    let temporary = PathBuf::from(format!(
        "/var/lib/incus-backup/resource-journal-{}-{}",
        std::process::id(),
        stamp()?
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    serde_json::to_writer_pretty(&mut file, &record)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    File::open(temporary.parent().ok_or("missing temporary parent")?)?.sync_all()?;
    File::open(path.parent().ok_or("missing journal parent")?)?.sync_all()?;
    Ok(())
}
fn apply_resources(project: &str, name: &str, plan: &ResourcePlan) -> Result<()> {
    check_capacity(project, plan)?;
    for c in &plan.changes {
        record_resource(c, "applying")?;
        if c.resource.starts_with("limits.") {
            set(project, name, &[format!("{}={}", c.resource, c.after)])?;
        } else if c.resource == "root" {
            let instance = query(project, &format!("instances/{name}"))?;
            let action = if instance["devices"]["root"].is_object() {
                "set"
            } else {
                "override"
            };
            execute(incus(project).args([
                "config",
                "device",
                action,
                name,
                "root",
                &format!("size={}", c.after),
            ]))?;
        } else {
            execute(incus(project).args([
                "storage",
                "volume",
                "set",
                "fast",
                &format!("{name}-{}", c.resource),
                &format!("size={}", c.after),
            ]))?;
        }
        let value = if c.resource.starts_with("limits.") {
            query(project, &format!("instances/{name}"))?["expanded_config"][&c.resource].clone()
        } else if c.resource == "root" {
            query(project, &format!("instances/{name}"))?["expanded_devices"]["root"]["size"]
                .clone()
        } else {
            query(
                project,
                &format!("storage-pools/fast/volumes/custom/{name}-{}", c.resource),
            )?["config"]["size"]
                .clone()
        };
        require(
            resource_change(
                &c.resource,
                value.as_str().ok_or("missing applied resource")?,
                &c.after,
            )?
            .is_none(),
            "resource update read-back failed",
        )?;
        record_resource(c, "applied")?;
    }
    Ok(())
}
pub struct Temp(pub PathBuf);
impl Temp {
    pub fn new() -> Result<Self> {
        let path = PathBuf::from(format!(
            "/var/tmp/deploy-guest-{}-{}",
            std::process::id(),
            stamp()?
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
pub fn stamp() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())
}
pub fn require(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(message.into())
    }
}
pub fn progress(message: &str) {
    let tool = std::env::args_os()
        .next()
        .filter(|p| p.to_string_lossy().contains("deploy-guest"))
        .map_or("backup-guests", |_| "deploy-guest");
    eprintln!("{tool}: {message}");
}
pub fn timed<T>(message: &str, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    progress(message);
    let start = Instant::now();
    let result = operation();
    let status = if result.is_ok() {
        "completed"
    } else {
        "failed"
    };
    progress(&format!(
        "{message} {status} after {:.1}s",
        start.elapsed().as_secs_f64()
    ));
    result
}
pub fn name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.as_bytes()[s.len() - 1].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
pub fn hex(s: &str, lengths: &[usize]) -> bool {
    lengths.contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn cmd(program: &str) -> Command {
    let mut c = Command::new(program);
    c.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", "/root")
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null());
    c
}
pub fn output(c: &mut Command) -> Result<Vec<u8>> {
    let out = c.output()?;
    require(
        out.status.success(),
        &format!(
            "{} failed: {}",
            c.get_program().to_string_lossy(),
            String::from_utf8_lossy(&out.stderr)
        ),
    )?;
    Ok(out.stdout)
}
pub fn execute(c: &mut Command) -> Result<()> {
    require(
        c.status()?.success(),
        &format!(
            "{} failed; inspect service state before retrying",
            c.get_program().to_string_lossy()
        ),
    )
}
pub fn json_output(c: &mut Command) -> Result<Value> {
    Ok(serde_json::from_slice(&output(c)?)?)
}
pub fn incus(project: &str) -> Command {
    let mut c = cmd("incus");
    c.args(["--force-local", "--project", project]);
    c
}
pub fn query(project: &str, path: &str) -> Result<Value> {
    let sep = if path.contains('?') { "&" } else { "?" };
    Ok(crate::incus_api::query(&format!(
        "/1.0/{path}{sep}project={project}"
    ))?)
}
pub fn as_user(config: &Config, program: &str) -> Result<Command> {
    let user = std::ffi::CString::new(config.fetch_user.as_str())?;
    // Fleet policy queries run concurrently. getpwnam uses shared static storage.
    let mut entry = std::mem::MaybeUninit::uninit();
    let mut buffer = vec![0u8; 16384];
    let mut pw = std::ptr::null_mut();
    loop {
        // SAFETY: the entry and scratch buffer remain live until home is copied.
        let rc = unsafe {
            libc::getpwnam_r(
                user.as_ptr(),
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut pw,
            )
        };
        if rc == libc::ERANGE && buffer.len() < 1024 * 1024 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc).into());
        }
        break;
    }
    require(!pw.is_null(), "fetch account does not exist")?;
    let (uid, gid, home) = unsafe {
        (
            (*pw).pw_uid,
            (*pw).pw_gid,
            std::ffi::CStr::from_ptr((*pw).pw_dir).to_str()?.to_owned(),
        )
    };
    require(uid != 0, "GitHub/Git fetch account must be unprivileged")?;
    let mut c = cmd(program);
    // References in the fetch user's checkout must not substitute a different
    // commit for the exact object ID from the release or recovery pair.
    c.env("GIT_NO_REPLACE_OBJECTS", "1");
    c.env("HOME", &home)
        .env("GH_CONFIG_DIR", format!("{home}/.config/gh"));
    unsafe {
        c.pre_exec(move || {
            if libc::setgroups(0, std::ptr::null()) != 0
                || libc::setgid(gid) != 0
                || libc::setuid(uid) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(c)
}
pub fn spec(config: &Config, kind: &str, revision: &str) -> Result<Spec> {
    recovery_spec(config, kind, revision)
}
// The archived Spec keeps its existing representation. Only volumes in the
// protected map are provisioned, archived and restored by the backup engine.
fn parse_deployment(bytes: &[u8]) -> Result<Spec> {
    let mut raw: Value = serde_json::from_slice(bytes)?;
    require(
        raw.get("unbacked_data").is_none(),
        "use volumes.data.backup",
    )?;
    if let Some(data) = raw["volumes"].get("data").cloned() {
        require(
            raw["volumes"].get("persist-data").is_none(),
            "ambiguous secondary volume",
        )?;
        match data["backup"]
            .as_bool()
            .ok_or("data requires an explicit backup boolean")?
        {
            true => {
                raw["volumes"]["data"]
                    .as_object_mut()
                    .unwrap()
                    .remove("backup");
            }
            false => {
                let mut volume = raw["volumes"]
                    .as_object_mut()
                    .unwrap()
                    .remove("data")
                    .unwrap();
                volume.as_object_mut().unwrap().remove("backup");
                raw["unbacked_data"] = volume;
            }
        }
    }
    Ok(serde_json::from_value(raw)?)
}

pub fn recovery_spec(config: &Config, kind: &str, revision: &str) -> Result<Spec> {
    require(
        name(kind) && hex(revision, &[40, 64]),
        "invalid service kind or source revision",
    )?;
    let source = output(as_user(config, "git")?.args([
        "-C",
        config.checkout.to_str().ok_or("non-UTF-8 checkout")?,
        "show",
        &format!("{revision}:guests/{kind}/deployment.nix"),
    ]))?;
    let source = String::from_utf8(source)?;
    let value = output(
        cmd("nix-instantiate")
            .args(["--eval", "--strict", "--json", "--restrict-eval", "--expr"])
            .arg(source),
    )?;
    let spec = parse_deployment(&value)?;
    require(
        matches!((spec.schema, &spec.backup), (1, None) | (2, Some(_)))
            && matches!(spec.instance_type.as_str(), "container" | "virtual-machine")
            && (spec.instance_type != "virtual-machine" || !spec.nesting)
            && name(&spec.profile),
        "unsupported deployment schema, instance type or profile",
    )?;
    if let Some(policy) = &spec.backup {
        policy.validate()?;
    }
    require(
        spec.upgrade.is_manual() || spec.backup.as_ref().is_some_and(|p| p.mode == "scheduled"),
        "automatic upgrades require scheduled backups",
    )?;
    spec.validate_render_request(kind)?;
    spec.validate_data_request(kind)?;
    storage::validate_layout(&spec.volumes)?;
    storage::bytes(&spec.root_size)?;
    if let Some(capabilities) = &config.capabilities {
        capabilities.check(&spec)?;
    }
    require(
        !spec.health.is_empty()
            && spec
                .health
                .iter()
                .all(|argv| !argv.is_empty() && argv[0].starts_with('/')),
        "health commands must be nonempty absolute argv arrays",
    )?;
    Ok(spec)
}
pub fn image_spec(
    config: &Config,
    project: &str,
    fingerprint: &str,
) -> Result<(Spec, String, String)> {
    require(
        hex(fingerprint, &[64]),
        "use a full immutable image fingerprint",
    )?;
    let image = query(project, &format!("images/{fingerprint}"))?;
    pinned_spec(config, fingerprint, &image)
}

fn pinned_spec(
    config: &Config,
    fingerprint: &str,
    image: &Value,
) -> Result<(Spec, String, String)> {
    require(
        hex(fingerprint, &[64])
            && image["fingerprint"] == fingerprint
            && matches!(
                image["type"].as_str(),
                Some("container" | "virtual-machine")
            )
            && image["cached"] == false
            && image["auto_update"] == false
            && image["expires_at"] == "0001-01-01T00:00:00Z"
            && image["properties"]["user.service.repository"] == config.repository,
        "image provenance or retention is invalid",
    )?;
    let kind = image["properties"]["user.service.kind"]
        .as_str()
        .ok_or("missing service kind")?;
    let revision = image["properties"]["user.service.revision"]
        .as_str()
        .ok_or("missing source revision")?;
    let spec = spec(config, kind, revision)?;
    require(
        image["type"] == spec.instance_type,
        "image type differs from pinned deployment",
    )?;
    Ok((spec, kind.into(), revision.into()))
}
fn previous_image_spec(
    config: &Config,
    project: &str,
    name: &str,
    fingerprint: &str,
) -> Result<(Value, Spec, String, String)> {
    require(hex(fingerprint, &[64]), "invalid installed fingerprint")?;
    query(project, &format!("images/{fingerprint}"))
        .and_then(|image| {
            let (spec, kind, revision) = pinned_spec(config, fingerprint, &image)?;
            Ok((image, spec, kind, revision))
        })
        .map_err(|error| {
            std::io::Error::other(format!(
                "cannot verify previous root image {fingerprint} for {project}/{name}: {error}\
             \nInspect the instance and image with:\
             \n  sudo incus info {name} --project {project}\
             \n  sudo incus config get {name} volatile.base_image --project {project}\
             \n  sudo incus image info {fingerprint} --project {project}\
             \nRestore that exact image and confirm its fingerprint before retrying the operation."
            ))
            .into()
        })
}
pub fn validate_instance(
    instance: &Value,
    project: &str,
    instance_name: &str,
    spec: &Spec,
) -> Result<()> {
    let config = &instance["expanded_config"];
    require(
        instance["name"] == instance_name
            && instance["type"] == spec.instance_type
            && instance["ephemeral"] == false
            && config["user.service.project"] == project
            && (if spec.instance_type == "container" {
                config["security.privileged"] == "false"
                    && config["security.nesting"] == if spec.nesting { "true" } else { "false" }
            } else {
                !spec.nesting
                    && config["security.privileged"].is_null()
                    && (config["security.nesting"].is_null()
                        || config["security.nesting"] == "false")
            })
            && config["security.guestapi"] == "true"
            && config["snapshots.schedule"]
                .as_str()
                .unwrap_or("")
                .is_empty(),
        "instance violates service identity or security contract",
    )?;
    let settings = config.as_object().ok_or("invalid expanded config")?;
    require(
        !settings.keys().any(|k| {
            k.starts_with("raw.")
                || k.starts_with("linux.kernel_modules")
                || k.starts_with("security.syscalls")
                || k == "security.idmap.isolated" && config[k] == "false"
        }),
        "unexpected low-level instance overrides",
    )?;
    let devices = instance["expanded_devices"]
        .as_object()
        .ok_or("missing expanded devices")?;
    spec.validate_render_device(instance)?;
    spec.validate_data_device(instance)?;
    require(
        devices.len()
            == spec.volumes.len()
                + 2
                + usize::from(spec.intel_render)
                + usize::from(spec.unbacked_data.is_some()),
        "expected only root, one network device and declared service devices",
    )?;
    let mut nic = 0;
    for (key, d) in devices {
        let keys: BTreeSet<_> = d
            .as_object()
            .ok_or("invalid device")?
            .keys()
            .map(String::as_str)
            .collect();
        match key.as_str() {
            "data" if spec.unbacked_data.is_some() => continue,
            "render" if spec.intel_render => continue,
            "root" => require(
                d["type"] == "disk"
                    && d["path"] == "/"
                    && d["pool"] == "fast"
                    && keys.is_subset(&BTreeSet::from(["type", "path", "pool", "size"])),
                "invalid root device",
            )?,
            "persist" | "persist-data" | "data" => require(
                d["type"] == "disk"
                    && spec.volumes.contains_key(key)
                    && d["path"] == format!("/{key}")
                    && (d["pool"] == "fast"
                        || matches!(key.as_str(), "persist-data" | "data") && d["pool"] == "bulk")
                    && d["source"] == format!("{instance_name}-{key}")
                    && (if spec.instance_type == "virtual-machine" {
                        d["io.bus"] == "virtiofs"
                            && keys == BTreeSet::from(["type", "path", "pool", "source", "io.bus"])
                    } else {
                        keys == BTreeSet::from(["type", "path", "pool", "source"])
                    }),
                "invalid persistence device",
            )?,
            _ => {
                require(
                    d["type"] == "nic"
                        && d["network"].as_str().is_some_and(name)
                        && keys.is_subset(&BTreeSet::from([
                            "type",
                            "name",
                            "network",
                            "security.ipv4_filtering",
                            "security.ipv6_filtering",
                        ])),
                    "unexpected device or host exposure",
                )?;
                nic += 1;
            }
        }
    }
    require(
        nic == 1
            && devices.contains_key("root")
            && spec.volumes.keys().all(|role| devices.contains_key(role)),
        "missing canonical devices",
    )
}
pub fn instance(project: &str, name: &str, spec: &Spec) -> Result<Value> {
    let value = query(project, &format!("instances/{name}"))?;
    validate_instance(&value, project, name, spec)?;
    storage::read(project, name, &value)?;
    Ok(value)
}
pub fn healthy(project: &str, name: &str, spec: &Spec) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(120) {
        let mut ok = true;
        for argv in &spec.health {
            let result = cmd("timeout")
                .args([
                    "-k",
                    "3",
                    "30",
                    "incus",
                    "--force-local",
                    "--project",
                    project,
                    "exec",
                    name,
                    "--",
                ])
                .args(argv)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if !result.success() {
                ok = false;
                break;
            }
        }
        if ok {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    Err("guest health checks failed; persistence and recovery snapshots were retained".into())
}
pub fn set(project: &str, name: &str, values: &[String]) -> Result<()> {
    execute(incus(project).args(["config", "set", name]).args(values))
}
struct Operation {
    previous: Spec,
    spec: Spec,
    revision: String,
    plan: StoragePlan,
}
fn operation(
    config: &Config,
    project: &str,
    name: &str,
    action: &str,
    target: &str,
) -> Result<Operation> {
    let current = query(project, &format!("instances/{name}"))?;
    let old_image = current["config"]["volatile.base_image"]
        .as_str()
        .ok_or("missing current image fingerprint")?;
    let (before, old_spec, old_kind, old_revision) =
        previous_image_spec(config, project, name, old_image)?;
    let old = instance(project, name, &old_spec)?;
    require(
        old["config"]["user.service.kind"] == old_kind
            && old["config"]["user.service.revision"] == old_revision,
        "current root image/revision is not retained or does not match",
    )?;
    require(
        old["status"] == "Running" || action == "rollback" && old["status"] == "Stopped",
        "upgrade requires a running service. Restore requires a running or stopped service",
    )?;
    require(
        query(project, &format!("instances/{name}/snapshots"))?
            .as_array()
            .is_some_and(Vec::is_empty),
        "manual instance snapshots block rebuild",
    )?;
    let (spec, revision, mut plan) = if action == "rollback" {
        let volumes = storage::read(project, name, &old)?;
        let recovery = storage::recovery(project, name, target, &volumes)?;
        require(
            recovery.source.uuid == BackupSource::read(&old)?.uuid,
            "recovery point belongs to a different instance",
        )?;
        let (mut spec, kind, revision) = image_spec(config, project, &recovery.source.image)?;
        require(
            kind == old_kind && revision == recovery.source.revision,
            "recovery root provenance mismatch",
        )?;
        // Restore the actual recorded layout, including an approved quota/pool
        // change, rather than guessing from the root's release defaults.
        spec.volumes = recovery.volumes.clone();
        let mut plan = StoragePlan::new(
            action,
            project,
            name,
            &old,
            &recovery.source.image,
            &spec.volumes,
        )?;
        plan.recovery_point = Some(target.into());
        plan.recovery = Some(recovery);
        (spec, revision, plan)
    } else {
        require(
            action == "upgrade" && hex(target, &[64]),
            "expected pinned upgrade target",
        )?;
        let after = query(project, &format!("images/{target}"))?;
        let (spec, kind, revision) = pinned_spec(config, target, &after)?;
        require(kind == old_kind, "upgrade must retain the service kind")?;
        upgrade::check(config, &kind, &before, &after, &spec)?;
        let mut target_layout = spec.volumes.clone();
        if old_spec.volumes.contains_key("persist-data") && spec.volumes.contains_key("data") {
            require(
                project == "prod" && spec.instance_type == "container",
                "data migration requires an isolated container upgrade",
            )?;
            let data = target_layout.remove("data").unwrap();
            storage::absent(project, &data.pool, &format!("{name}-data"))?;
            target_layout.insert("persist-data".into(), data);
        }
        let plan = StoragePlan::new(action, project, name, &old, target, &target_layout)?;
        (spec, revision, plan)
    };
    if let Some(capabilities) = &config.capabilities {
        capabilities.check(&spec)?;
    }
    require(
        spec.unbacked_data == old_spec.unbacked_data,
        "changing unbacked data requires a separate migration",
    )?;
    let mut before_rename = spec.clone();
    if plan.to.contains_key("persist-data") && spec.volumes.contains_key("data") {
        before_rename.volumes.clone_from(&plan.to);
    }
    validate_instance(&old, project, name, &before_rename)?;
    spec.check_render_host(project)?;
    spec.check_unbacked_data(project)?;
    spec.check_unbacked_data_owner(project, Some(name))?;
    // Use one action name for the plan and its subsequently locked execution.
    plan.operation = action.into();
    if action == "upgrade" {
        plan.resources = Some(resource_plan(
            project,
            name,
            &plan.target_image,
            &spec,
            &old,
        )?);
    }
    if project == "prod" && action == "upgrade" {
        isolation::preflight(&plan)?;
    }
    quota::replacement(&plan)?;
    Ok(Operation {
        previous: old_spec,
        spec,
        revision,
        plan,
    })
}
pub struct Approvals<'a> {
    pub token: Option<&'a str>,
    pub backup_source: Option<&'a BackupSource>,
}
pub fn apply_operation(
    config: &Config,
    project: &str,
    name: &str,
    action: &str,
    target: &str,
    approvals: Approvals<'_>,
) -> Result<()> {
    apply_with_point(
        config,
        project,
        name,
        action,
        target,
        approvals,
        std::env::var("INCUS_BACKUP_RECOVERY_POINT").ok(),
    )
}

pub fn apply_with_point(
    config: &Config,
    project: &str,
    name: &str,
    action: &str,
    target: &str,
    approvals: Approvals<'_>,
    point: Option<String>,
) -> Result<()> {
    let Approvals {
        token: approval,
        backup_source,
    } = approvals;
    let op = timed(
        &format!("rechecking {action} plan for {project}/{name} under lock"),
        || operation(config, project, name, action, target),
    )?;
    op.plan.approve(approval)?;
    let backup_point = if project == "prod" {
        require(
            backup_source.is_some_and(|source| *source == op.plan.source),
            "root identity changed while obtaining the backup; retry the operation",
        )?;
        let point = point.ok_or("fresh verified backup receipt is missing")?;
        require(
            point.starts_with("backup-guests-"),
            "invalid backup receipt",
        )?;
        Some(point)
    } else {
        None
    };
    let retention = stamp()?.to_string();
    let point = format!(
        "pre-{}-{retention}",
        if action == "rollback" {
            "rollback"
        } else {
            "upgrade"
        }
    );
    let recovery = Recovery {
        schema: 1,
        point: point.clone(),
        project: project.into(),
        instance: name.into(),
        source: op.plan.source.clone(),
        volumes: op.plan.from.clone(),
        backup: backup_point.clone(),
    };
    set(
        project,
        name,
        &[
            format!("user.service.previous-image={}", op.plan.source.image),
            format!("user.service.recovery-point={point}"),
            format!(
                "user.service.backup-point={}",
                backup_point.as_deref().unwrap_or("")
            ),
        ],
    )?;
    if query(project, &format!("instances/{name}"))?["status"] == "Running" {
        if project == "prod" && action == "upgrade" {
            crate::progress::emit(name, crate::progress::Event::Phase("Stopping guest".into()));
            crate::progress::emit(name, crate::progress::Event::DowntimeStart);
        }
        timed(&format!("gracefully stopping {project}/{name}"), || {
            execute(incus(project).args(["stop", name, "--timeout", "120"]))
        })?;
    }
    require(
        query(project, &format!("instances/{name}"))?["status"] == "Stopped",
        "guest did not stop cleanly",
    )?;
    if project == "prod" && action == "upgrade" {
        return isolation::run(&op, recovery);
    }
    let recovery = timed(
        &format!("snapshotting persistence for {project}/{name}"),
        || storage::snapshot(project, name, &point, &recovery),
    )?;
    if action == "rollback" {
        // Re-read every immutable member after quiescing, before changing any
        // device. An incomplete or altered set must never be restored.
        let record = storage::recovery(project, name, target, &op.plan.from)?;
        require(
            op.plan.recovery.as_ref() == Some(&record),
            "recovery point changed after approval",
        )?;
        storage::restore(
            &op.plan,
            target,
            &retention,
            op.spec.instance_type == "virtual-machine",
        )?;
    } else {
        op.plan.apply(&retention, &point)?;
        require(
            storage::recovery(project, name, &point, &op.plan.to)? == recovery,
            "storage change did not preserve the complete recovery snapshot set",
        )?;
    }
    let stopped = instance(project, name, &op.spec)?;
    require(
        storage::read(project, name, &stopped)? == op.plan.to,
        "applied storage does not match the approved plan",
    )?;
    if action == "upgrade" {
        apply_resources(
            project,
            name,
            op.plan
                .resources
                .as_ref()
                .ok_or("missing approved resource plan")?,
        )?;
    }
    timed(
        &format!("rebuilding Incus root for {project}/{name}"),
        || execute(incus(project).args(["rebuild", &op.plan.target_image, name])),
    )?;
    // Record the root that actually exists even if boot or application health
    // fails, so explicit rollback can still validate its provenance.
    set(
        project,
        name,
        &[format!("user.service.revision={}", op.revision)],
    )?;
    timed(&format!("starting {project}/{name}"), || {
        execute(incus(project).args(["start", name]))
    })?;
    instance(project, name, &op.spec)?;
    timed(&format!("checking health of {project}/{name}"), || {
        healthy(project, name, &op.spec)
    })?;
    let action = if action == "rollback" {
        "restore"
    } else {
        action
    };
    println!("Completed {action} for {project}/{name}; retained {point}, all persistence snapshots and previous image {}. Retained source volumes require explicit operator cleanup after the recovery window.", op.plan.source.image);
    Ok(())
}
pub fn config() -> Result<Config> {
    let config: Config = serde_json::from_slice(&fs::read("/etc/deploy-guest.json")?)?;
    require(
        config.checkout.is_absolute()
            && config.repository.split('/').count() == 2
            && config
                .repository
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b)),
        "invalid deployment configuration",
    )?;
    Ok(config)
}
pub fn validate_devices(instance: &Value, name: &str, spec: &Spec) -> Result<()> {
    spec.validate_render_device(instance)?;
    spec.validate_data_device(instance)?;
    let devices = instance["expanded_devices"]
        .as_object()
        .ok_or("missing device layout")?;
    let mut nic = 0;
    for (key, d) in devices {
        match d["type"].as_str() {
            Some("disk") if key == "data" && spec.unbacked_data.is_some() => continue,
            Some("unix-char") if key == "render" && spec.intel_render => continue,
            Some("nic") => {
                require(
                    d["network"].as_str().is_some_and(crate::lifecycle::name)
                        && d["nictype"].is_null(),
                    "restore requires a managed network",
                )?;
                nic += 1;
            }
            Some("disk") if d["path"] == "/" => {
                require(key == "root" && d["pool"] == "fast", "invalid root device")?
            }
            Some("disk")
                if d["path"] == "/persist"
                    || d["path"] == "/persist-data"
                    || d["path"] == "/data" =>
            {
                require(
                    spec.volumes().iter().any(|(role, _)| *role == key)
                        && d["path"] == format!("/{key}")
                        && d["source"] == format!("{name}-{key}")
                        && (d["pool"] == "fast"
                            || matches!(key.as_str(), "persist-data" | "data")
                                && d["pool"] == "bulk")
                        && d["dependent"].as_str().unwrap_or("false") == "false"
                        && d["io.cache"] != "unsafe"
                        && d["source.snapshot"].is_null()
                        && d["shift"].is_null(),
                    "invalid persistent device",
                )?;
                if spec.instance_type == "virtual-machine" {
                    require(
                        d["io.bus"] == "virtiofs",
                        "VM restore requires explicit VirtioFS",
                    )?;
                }
            }
            _ => {
                return Err(
                    "external or unsupported devices require the reviewed manual restore procedure"
                        .into(),
                )
            }
        }
    }
    require(
        nic == 1
            && devices.len()
                == 2 + spec.volumes.len()
                    + usize::from(spec.intel_render)
                    + usize::from(spec.unbacked_data.is_some())
            && devices.contains_key("root")
            && spec
                .volumes()
                .iter()
                .all(|(role, _)| devices.contains_key(*role)),
        "missing canonical restore devices",
    )
}
fn checked_operation(
    config: &Config,
    project: &str,
    instance: &str,
    action: &str,
    target: &str,
) -> Result<Operation> {
    let op = timed(
        &format!("planning {action} for {project}/{}", instance),
        || {
            let op = operation(config, project, instance, action, target)?;
            op.plan.check()?;
            Ok(op)
        },
    )?;
    if project == "prod" && Path::new("/etc/backup-guests-instances.json").try_exists()? {
        let before = op
            .previous
            .backup
            .clone()
            .unwrap_or_else(crate::policy::Policy::legacy);
        let after = op
            .spec
            .backup
            .clone()
            .unwrap_or_else(crate::policy::Policy::legacy);
        if before != after {
            eprintln!(
                "Backup policy change for {instance}\n  Current  {}\n  Proposed {}",
                before.summary()?,
                after.summary()?
            );
        }
    }
    Ok(op)
}

pub fn review_root_change(
    config: &Config,
    project: &str,
    instance: &str,
    target: &str,
    previous: Option<&str>,
) -> Result<(String, String)> {
    let op = checked_operation(config, project, instance, "upgrade", target)?;
    if let Some(expected) = previous {
        require(
            !op.plan.to.contains_key("persist-data") || !op.spec.volumes.contains_key("data"),
            "data migration requires a manual upgrade",
        )?;
        require(
            expected == op.plan.source.image,
            "intermediate root changed",
        )?;
        let prior = &op.previous;
        let live = query(project, &format!("instances/{instance}"))?;
        let prior_resources =
            resource_plan(project, instance, &op.plan.source.image, prior, &live)?;
        require(
            prior_resources.changes.is_empty() && prior.volumes.len() == op.plan.from.len(),
            "intermediate resources changed",
        )?;
        for (role, volume) in &prior.volumes {
            let actual = op.plan.from.get(role).ok_or("intermediate role changed")?;
            require(
                actual.pool == volume.pool
                    && storage::bytes(&actual.size)? == storage::bytes(&volume.size)?,
                "intermediate layout changed",
            )?;
        }
    }
    let mut summary = format!(
        "  Root image      {:.12} → {:.12}\n",
        op.plan.source.image, op.plan.target_image
    );
    if op.previous.schema != op.spec.schema {
        summary.push_str(&format!(
            "  Contract        schema {} → {}\n",
            op.previous.schema, op.spec.schema
        ));
    }
    if op.previous.upgrade != op.spec.upgrade {
        summary.push_str(&format!(
            "  Upgrade policy  {} → {}\n",
            op.previous.upgrade.label(),
            op.spec.upgrade.label()
        ));
    }
    if op.previous.backup != op.spec.backup {
        let policy = op
            .spec
            .backup
            .clone()
            .unwrap_or_else(crate::policy::Policy::legacy);
        let previous = op
            .previous
            .backup
            .clone()
            .unwrap_or_else(crate::policy::Policy::legacy);
        if previous != policy {
            summary.push_str(&format!("  Current policy  {}\n", previous.summary()?));
        }
        summary.push_str(&format!("  Backup policy   {}\n", policy.summary()?));
    }
    if op.previous.health != op.spec.health {
        summary.push_str("  Guest health checks change\n");
    }
    if op.plan.to.contains_key("persist-data") && op.spec.volumes.contains_key("data") {
        summary.push_str("  Offline migration   rename -persist-data to -data, mount /data, retain backup coverage\n");
    }
    summary.push_str(&op.plan.confirmation_summary()?);
    summary.push_str(&quota::summary(&op.plan)?);
    Ok((op.plan.token()?, summary))
}

pub enum Consent<'a> {
    Prompt,
    Explicit,
    Reviewed(&'a str),
}

pub fn prepare_root_change(
    config: &Config,
    project: &str,
    instance: &str,
    action: &str,
    target: &str,
    consent: Consent<'_>,
    lock: &mut Command,
) -> Result<(Option<BackupSource>, String)> {
    let op = checked_operation(config, project, instance, action, target)?;
    let approved = op.plan.token()?;
    if let Consent::Reviewed(token) = consent {
        require(
            action == "upgrade" && token == approved,
            "upgrade plan changed after review",
        )?;
    }
    confirm_operation(&op.plan, !matches!(consent, Consent::Prompt))?;
    let mut expected = None;
    if project == "prod" {
        let before = if op.spec.instance_type == "virtual-machine" {
            Some(op.previous)
        } else {
            None
        };
        expected = Some(op.plan.source);
        let since = stamp()?.to_string();
        let template = if action == "upgrade"
            && Path::new("/etc/backup-guests-instances.json").try_exists()?
        {
            "backup-guests-rotation"
        } else {
            "backup-guests-service"
        };
        let unit = format!("{template}@{instance}.service");
        timed(
            &format!("running required off-host backup via {unit}"),
            || {
                let _request = crate::progress::rotation_request(instance);
                execute(cmd("systemctl").args(["start", &unit]))
            },
        )?;
        // The safety capture resumes a VM before upload. A deduplicated upload
        // may finish before its agent can handle another graceful shutdown.
        if let Some(before) = before {
            timed("waiting for the resumed VM before the root change", || {
                healthy(project, instance, &before)
            })?;
        }
        lock.args(["--require-backup", instance, &since]);
    }
    Ok((expected, approved))
}
pub fn require_supervisor() -> Result<()> {
    let parent = fs::read_link(format!("/proc/{}/exe", unsafe { libc::getppid() }))?;
    require(
        parent
            .file_name()
            .is_some_and(|n| n == "backup-guests" || n == ".backup-guests-wrapped"),
        "internal worker requires the backup-guests lock supervisor",
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resource_sizes_are_compared_without_allowing_shrinkage() {
        assert_eq!(bytes("1GiB").unwrap(), 1_073_741_824);
        assert_eq!(bytes("1GB").unwrap(), 1_000_000_000);
        for bad in ["", "-1GiB", "1.5GiB", "50%", "18446744073709551615TiB"] {
            assert!(bytes(bad).is_err(), "{bad}");
        }
        assert!(resource_change("root", "1073741824", "1GiB")
            .unwrap()
            .is_none());
        assert!(resource_change("persist-data", "1GiB", "2GiB")
            .unwrap()
            .is_some());
        for resource in ["root", "persist", "persist-data"] {
            assert!(resource_change(resource, "2GiB", "1GiB").is_err());
            assert!(resource_change(resource, "", "1GiB").is_err());
            assert!(resource_change(resource, "0", "1GiB").is_err());
        }
        assert!(resource_change("limits.memory", "2GiB", "1GiB")
            .unwrap()
            .is_some());
        assert!(resource_change("limits.memory", "", "1GiB")
            .unwrap()
            .is_some());
        assert!(resource_change("limits.cpu", "0-3", "2").is_err());
        assert!(resource_change("limits.cpu", "2", "0").is_err());
        assert!(resource_change("limits.cpu", "2", "1").unwrap().is_some());
    }
    #[test]
    fn device_validation_rejects_host_paths_and_privilege() {
        let spec:Spec=serde_json::from_value(json!({"schema":1,"instance_type":"container","profile":"default","root_size":"1GiB","volumes":{"persist":{"pool":"fast","size":"1GiB"}},"nesting":true,"cpu":"1","memory":"1GiB","health":[["/bin/true"]]})).unwrap();
        let mut instance = json!({"name":"demo","type":"container","ephemeral":false,"expanded_config":{"user.service.project":"test","security.privileged":"false","security.nesting":"true","security.guestapi":"true"},"expanded_devices":{"root":{"type":"disk","path":"/","pool":"fast"},"persist":{"type":"disk","path":"/persist","pool":"fast","source":"demo-persist"},"eth0":{"type":"nic","name":"eth0","network":"incusbr0"}}});
        assert!(validate_instance(&instance, "test", "demo", &spec).is_ok());
        instance["expanded_devices"]["persist"]["source"] = json!("/persist/host");
        assert!(validate_instance(&instance, "test", "demo", &spec).is_err());
        instance["expanded_devices"]["persist"]["source"] = json!("demo-persist");
        instance["expanded_config"]["security.privileged"] = json!("true");
        assert!(validate_instance(&instance, "test", "demo", &spec).is_err());
    }
    #[test]
    fn validates_two_volume_devices_and_refuses_external_or_missing_mounts() {
        let spec: Spec = serde_json::from_value(json!({"schema":1,"instance_type":"container","profile":"default","root_size":"1GiB","volumes":{"persist":{"pool":"fast","size":"1GiB"},"persist-data":{"pool":"fast","size":"2TiB"}},"nesting":false,"cpu":"1","memory":"1GiB","health":[["/bin/true"]]})).unwrap();
        let good = json!({"name":"demo","type":"container","ephemeral":false,"expanded_config":{"user.service.project":"test","security.privileged":"false","security.nesting":"false","security.guestapi":"true"},"expanded_devices":{"root":{"type":"disk","path":"/","pool":"fast"},"persist":{"type":"disk","path":"/persist","pool":"fast","source":"demo-persist"},"persist-data":{"type":"disk","path":"/persist-data","pool":"bulk","source":"demo-persist-data"},"eth0":{"type":"nic","network":"incusbr0"}}});
        assert!(validate_instance(&good, "test", "demo", &spec).is_ok());
        for (key, value) in [
            ("path", "/data"),
            ("pool", "other"),
            ("source", "other-persist-data"),
            ("dependent", "true"),
            ("io.cache", "unsafe"),
        ] {
            let mut bad = good.clone();
            bad["expanded_devices"]["persist-data"][key] = json!(value);
            assert!(
                validate_instance(&bad, "test", "demo", &spec).is_err(),
                "{key}"
            );
        }
        let mut bad = good.clone();
        bad["expanded_devices"]
            .as_object_mut()
            .unwrap()
            .remove("persist-data");
        assert!(validate_instance(&bad, "test", "demo", &spec).is_err());
        let mut bad = good;
        bad["expanded_devices"]["persist"]["pool"] = json!("bulk");
        assert!(validate_instance(&bad, "test", "demo", &spec).is_err());
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    #[test]
    fn reject_unavailable_host_resources_before_import_and_restore() {
        let host: Capabilities = serde_json::from_value(json!({
            "virtualMachines":false, "render":false, "nesting":false,
            "profiles":["default"], "pools":["fast"]
        }))
        .unwrap();
        let spec: Spec = serde_json::from_value(json!({
            "schema":1, "instance_type":"container", "profile":"default", "root_size":"1GiB",
            "volumes":{"persist":{"pool":"fast","size":"1GiB"}}, "nesting":false,
            "cpu":"1", "memory":"1GiB", "health":[["/bin/true"]]
        }))
        .unwrap();
        host.check(&spec).unwrap();
        for unsupported in [
            Spec {
                instance_type: "virtual-machine".into(),
                ..spec.clone()
            },
            Spec {
                profile: "home-assistant".into(),
                ..spec.clone()
            },
            Spec {
                intel_render: true,
                ..spec.clone()
            },
            Spec {
                nesting: true,
                ..spec.clone()
            },
        ] {
            assert!(host.check(&unsupported).is_err());
        }
        let mut bulk = spec.volumes["persist"].clone();
        bulk.pool = "bulk".into();
        let mut data = spec;
        data.volumes.insert("persist-data".into(), bulk);
        assert!(host.check(&data).is_err());
    }
}
