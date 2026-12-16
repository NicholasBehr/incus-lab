mod remove;
mod restore;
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

mod storage;
use storage::{Recovery, StoragePlan, Volume};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    repository: String,
    checkout: PathBuf,
    fetch_user: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Spec {
    schema: u32,
    instance_type: String,
    profile: String,
    root_size: String,
    volumes: BTreeMap<String, Volume>,
    nesting: bool,
    cpu: String,
    memory: String,
    health: Vec<Vec<String>>,
}
impl Spec {
    fn volumes(&self) -> Vec<(&str, &str)> {
        self.volumes
            .iter()
            .map(|(role, volume)| (role.as_str(), volume.size.as_str()))
            .collect()
    }
}
use backup_guests::local::BackupSource;
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ResourceChange {
    resource: String,
    before: String,
    after: String,
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ResourcePlan {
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
            "recover"
        } else {
            &plan.operation
        },
        yes,
    )
}
fn confirm_changes(summary: &str, action: &str, yes: bool) -> Result<()> {
    eprint!("{summary}");
    if yes {
        return Ok(());
    }
    require(
        io::stdin().is_terminal(),
        "deployment changes need a terminal; use --yes-resources for rotate or --yes-data-loss for recover/remove to approve explicitly",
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
fn record_resource(change: &ResourceChange, phase: &str) -> Result<()> {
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
struct Temp(PathBuf);
impl Temp {
    fn new() -> Result<Self> {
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
fn stamp() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())
}
fn utc_timestamp() -> Result<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let seconds: libc::time_t = now.as_secs().try_into()?;
    let mut value = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::gmtime_r(&seconds, value.as_mut_ptr()) }.is_null() {
        return Err("cannot format image creation time as UTC".into());
    }
    let value = unsafe { value.assume_init() };
    Ok(format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}",
        value.tm_year + 1900,
        value.tm_mon + 1,
        value.tm_mday,
        value.tm_hour,
        value.tm_min,
        value.tm_sec
    ))
}
fn require(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(message.into())
    }
}
fn progress(message: &str) {
    eprintln!("deploy-guest: {message}");
}
fn timed<T>(message: &str, operation: impl FnOnce() -> Result<T>) -> Result<T> {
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
fn name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.as_bytes()[s.len() - 1].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn hex(s: &str, lengths: &[usize]) -> bool {
    lengths.contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn image_alias(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn resolve_image(project: &str, reference: &str) -> Result<String> {
    if hex(reference, &[64]) {
        return Ok(reference.into());
    }
    require(
        image_alias(reference),
        "use a local image alias or full immutable fingerprint",
    )?;
    let alias = query(project, &format!("images/aliases/{reference}"))?;
    require(
        alias["name"] == reference,
        "image alias response does not match the requested alias",
    )?;
    let fingerprint = alias["target"]
        .as_str()
        .ok_or("image alias has no fingerprint")?;
    require(
        hex(fingerprint, &[64]),
        "image alias has an invalid target fingerprint",
    )?;
    progress(&format!(
        "resolved image {reference} to {fingerprint}; this operation is pinned to that fingerprint"
    ));
    Ok(fingerprint.into())
}
fn cmd(program: &str) -> Command {
    let mut c = Command::new(program);
    c.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", "/root")
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null());
    c
}
fn output(c: &mut Command) -> Result<Vec<u8>> {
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
fn execute(c: &mut Command) -> Result<()> {
    require(
        c.status()?.success(),
        &format!(
            "{} failed; inspect service state before retrying",
            c.get_program().to_string_lossy()
        ),
    )
}
fn json_output(c: &mut Command) -> Result<Value> {
    Ok(serde_json::from_slice(&output(c)?)?)
}
fn incus(project: &str) -> Command {
    let mut c = cmd("incus");
    c.args(["--force-local", "--project", project]);
    c
}
fn query(project: &str, path: &str) -> Result<Value> {
    json_output(cmd("incus").args([
        "--force-local",
        "query",
        &format!(
            "/1.0/{path}{}project={project}",
            if path.contains('?') { "&" } else { "?" }
        ),
    ]))
}
fn as_user(config: &Config, program: &str) -> Result<Command> {
    let user = std::ffi::CString::new(config.fetch_user.as_str())?;
    let pw = unsafe { libc::getpwnam(user.as_ptr()) };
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
fn gh(config: &Config, endpoint: &str) -> Result<Command> {
    let mut c = as_user(config, "gh")?;
    c.args([
        "api",
        "--hostname",
        "github.com",
        &format!("repos/{}/{endpoint}", config.repository),
    ]);
    Ok(c)
}
fn spec(config: &Config, kind: &str, revision: &str) -> Result<Spec> {
    let spec = recovery_spec(config, kind, revision)?;
    require(
        spec.instance_type == "container",
        "create/rotate currently support containers only",
    )?;
    Ok(spec)
}
fn recovery_spec(config: &Config, kind: &str, revision: &str) -> Result<Spec> {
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
    let spec: Spec = serde_json::from_slice(&value)?;
    require(
        spec.schema == 1
            && matches!(spec.instance_type.as_str(), "container" | "virtual-machine")
            && name(&spec.profile),
        "unsupported deployment schema, instance type or profile",
    )?;
    storage::validate_layout(&spec.volumes)?;
    storage::bytes(&spec.root_size)?;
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
fn sha256(path: &Path) -> Result<String> {
    let bytes = output(cmd("sha256sum").arg(path))?;
    let text = String::from_utf8(bytes)?;
    let hash = text.split_whitespace().next().ok_or("missing checksum")?;
    require(hex(hash, &[64]), "invalid checksum output")?;
    Ok(hash.into())
}
fn fields(text: &str) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for line in text.lines() {
        let (k, v) = line.split_once('=').ok_or("invalid release field")?;
        require(
            result.insert(k.into(), v.into()).is_none(),
            "duplicate release field",
        )?;
    }
    Ok(result)
}
fn archive_files(list: &str) -> Result<BTreeSet<String>> {
    let mut entries = BTreeSet::new();
    for file in list.lines() {
        require(
            [
                "metadata.tar.gz",
                "metadata.tar.xz",
                "rootfs.tar.xz",
                "source-revision.txt",
                "flake.lock",
                "release.txt",
                "SHA256SUMS",
            ]
            .contains(&file)
                && entries.insert(file.into()),
            "artifact contains an unexpected or duplicate path",
        )?;
    }
    require(
        entries.len() == 6
            && entries.contains("rootfs.tar.xz")
            && entries.contains("SHA256SUMS")
            && entries.contains("source-revision.txt")
            && entries.contains("flake.lock")
            && entries.contains("release.txt"),
        "artifact file set is incomplete",
    )?;
    Ok(entries)
}
fn run_revision(run: &Value) -> Result<&str> {
    require(
        run["conclusion"] == "success"
            && run["status"] == "completed"
            && run["head_branch"] == "main"
            && run["path"] == ".github/workflows/build-guest.yml"
            && run["event"] == "workflow_dispatch",
        "run must be a successful Build guest dispatch from main",
    )?;
    let rev = run["head_sha"]
        .as_str()
        .ok_or("run has no source revision")?;
    require(hex(rev, &[40, 64]), "invalid source revision")?;
    Ok(rev)
}
fn artifact_kind<'a>(artifact_name: &'a str, revision: &str) -> Result<&'a str> {
    let suffix = format!("-{revision}");
    let kind = artifact_name
        .strip_suffix(&suffix)
        .ok_or("artifact name does not match the workflow revision")?;
    require(name(kind), "artifact has an invalid service name")?;
    Ok(kind)
}
fn checksums(text: &str, expected: &BTreeSet<String>) -> Result<BTreeMap<String, String>> {
    let mut sums = BTreeMap::new();
    for line in text.lines() {
        let (hash, file) = line.split_once("  ").ok_or("invalid SHA256SUMS line")?;
        require(
            hex(hash, &[64])
                && file != "SHA256SUMS"
                && expected.contains(file)
                && sums.insert(file.into(), hash.into()).is_none(),
            "invalid, duplicate or unexpected checksum",
        )?;
    }
    require(sums.len() + 1 == expected.len(), "missing file checksums")?;
    Ok(sums)
}
#[derive(Deserialize, Serialize)]
struct PreparedImport {
    directory: PathBuf,
    kind: String,
    revision: String,
    metadata: String,
}

fn prepare_import(config: &Config, run: &str, temp: &Temp) -> Result<PreparedImport> {
    require(
        !run.is_empty() && run.bytes().all(|b| b.is_ascii_digit()),
        "invalid GitHub Actions run ID",
    )?;
    progress(&format!("checking GitHub Actions run {run}"));
    let info = json_output(&mut gh(config, &format!("actions/runs/{run}"))?)?;
    let revision = run_revision(&info)?;
    progress("locating the run's unexpired service artifact");
    let artifacts = json_output(&mut gh(
        config,
        &format!("actions/runs/{run}/artifacts?per_page=100"),
    )?)?;
    let items = artifacts["artifacts"]
        .as_array()
        .ok_or("missing artifacts")?;
    require(
        artifacts["total_count"].as_u64() == Some(items.len() as u64),
        "artifact pagination is unsupported",
    )?;
    let matches: Vec<_> = items
        .iter()
        .filter(|a| {
            a["expired"] == false
                && a["name"]
                    .as_str()
                    .is_some_and(|artifact_name| artifact_kind(artifact_name, revision).is_ok())
        })
        .collect();
    require(
        matches.len() == 1,
        "expected exactly one unexpired service artifact",
    )?;
    let artifact = matches[0];
    let kind = artifact_kind(
        artifact["name"].as_str().ok_or("artifact has no name")?,
        revision,
    )?
    .to_owned();
    progress(&format!(
        "run succeeded for {kind} at {revision}; validating its service definition"
    ));
    progress("fetching the exact source commit for provenance checks");
    execute(as_user(config, "git")?.args([
        "-C",
        config.checkout.to_str().ok_or("non-UTF-8 checkout")?,
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "origin",
        revision,
    ]))?;
    spec(config, &kind, revision)?; // Exact Git definition must already be available locally.
    let id = artifact["id"].as_u64().ok_or("invalid artifact ID")?;
    let digest = artifact["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .ok_or("GitHub artifact digest is missing")?;
    require(hex(digest, &[64]), "invalid GitHub artifact digest")?;
    let zip = temp.0.join("artifact.zip");
    timed(&format!("downloading artifact {id}"), || {
        execute(gh(config, &format!("actions/artifacts/{id}/zip"))?.stdout(File::create(&zip)?))
    })?;
    let verification = Instant::now();
    progress(&format!("verifying artifact digest sha256:{digest}"));
    require(
        sha256(&zip)? == digest,
        "download differs from GitHub artifact digest",
    )?;
    let files = archive_files(&String::from_utf8(output(
        cmd("unzip").arg("-Z1").arg(&zip),
    )?)?)?;
    progress("checking release file checksums and source provenance");
    for file in &files {
        // Extract individually to pre-opened files: never trust ZIP paths/symlinks/modes.
        execute(
            cmd("unzip")
                .arg("-p")
                .arg(&zip)
                .arg(file)
                .stdout(File::create(temp.0.join(file))?),
        )?;
    }
    for (file, hash) in checksums(&fs::read_to_string(temp.0.join("SHA256SUMS"))?, &files)? {
        require(
            sha256(&temp.0.join(file))? == hash,
            "release checksum mismatch",
        )?;
    }
    require(
        fs::read_to_string(temp.0.join("source-revision.txt"))?.trim() == revision,
        "artifact revision differs from workflow revision",
    )?;
    let release = fields(&fs::read_to_string(temp.0.join("release.txt"))?)?;
    let metadata = release.get("metadata").ok_or("missing metadata name")?;
    require(
        release.len() == 4
            && release.get("guest").map(String::as_str) == Some(kind.as_str())
            && release.get("project").map(String::as_str) == Some("runtime")
            && release.get("payload").map(String::as_str) == Some("rootfs.tar.xz")
            && ["metadata.tar.gz", "metadata.tar.xz"].contains(&metadata.as_str())
            && files.contains(metadata),
        "unsupported release declaration",
    )?;
    let embedded = output(
        cmd("tar")
            .arg("-xOf")
            .arg(temp.0.join(metadata))
            .arg("./service-source-revision"),
    )?;
    require(
        String::from_utf8(embedded)?.trim() == revision,
        "image metadata lacks the matching source pin",
    )?;
    fs::remove_file(zip)?;
    progress(&format!(
        "verified artifact in {:.1}s",
        verification.elapsed().as_secs_f64()
    ));
    Ok(PreparedImport {
        directory: temp.0.clone(),
        kind,
        revision: revision.into(),
        metadata: metadata.clone(),
    })
}

fn publish_import(config: &Config, project: &str, prepared: PreparedImport) -> Result<()> {
    let PreparedImport {
        directory,
        kind,
        revision,
        metadata,
    } = prepared;
    let base = format!("{kind}-{}", utc_timestamp()?);
    let aliases = query(project, "images/aliases?recursion=1")?;
    let aliases = aliases.as_array().ok_or("invalid image alias list")?;
    let alias_exists = |alias: &str| aliases.iter().any(|entry| entry["name"] == alias);
    let alias = if alias_exists(&base) {
        format!("{base}-{}", stamp()?)
    } else {
        base
    };
    require(
        !alias_exists(&alias),
        "image alias already exists; retry import later",
    )?;
    timed(
        &format!("importing verified {kind} image into Incus project {project}"),
        || {
            execute(
                incus(project)
                    .args(["image", "import"])
                    .arg(directory.join(metadata))
                    .arg(directory.join("rootfs.tar.xz"))
                    .args(["--alias", &alias]),
            )
        },
    )?;
    let imported = query(project, &format!("images/aliases/{alias}"))?;
    let fingerprint = imported["target"]
        .as_str()
        .ok_or("image alias has no fingerprint")?;
    require(hex(fingerprint, &[64]), "invalid imported fingerprint")?;
    let image = query(project, &format!("images/{fingerprint}"))?;
    require(
        image["type"] == "container"
            && image["cached"] == false
            && image["auto_update"] == false
            && image["expires_at"] == "0001-01-01T00:00:00Z",
        "image must be a retained, non-updating container image",
    )?;
    for (key, value) in [
        ("kind", kind.as_str()),
        ("revision", revision.as_str()),
        ("repository", config.repository.as_str()),
    ] {
        if let Some(old) = image["properties"][format!("user.service.{key}")].as_str() {
            require(old == value, "existing image has conflicting provenance")?;
        }
    }
    let description = format!("incus-lab {kind} service ({})", &revision[..8]);
    execute(incus(project).args([
        "image",
        "set-property",
        fingerprint,
        &format!("description={description}"),
        &format!("user.service.kind={kind}"),
        &format!("user.service.revision={revision}"),
        &format!("user.service.repository={}", config.repository),
    ]))?;
    progress(&format!("retaining image alias {alias}"));
    progress(&format!(
        "import complete: {kind} revision {revision}; image alias {alias}; fingerprint {fingerprint}"
    ));
    // The operator-facing reference is also directly accepted by create/rotate.
    println!("{alias}");
    Ok(())
}
fn image_spec(config: &Config, project: &str, fingerprint: &str) -> Result<(Spec, String, String)> {
    require(
        hex(fingerprint, &[64]),
        "use a full immutable image fingerprint",
    )?;
    let image = query(project, &format!("images/{fingerprint}"))?;
    require(
        image["fingerprint"] == fingerprint
            && image["type"] == "container"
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
    Ok((spec(config, kind, revision)?, kind.into(), revision.into()))
}
fn previous_image_spec(
    config: &Config,
    project: &str,
    name: &str,
    fingerprint: &str,
) -> Result<(Spec, String, String)> {
    image_spec(config, project, fingerprint).map_err(|error| {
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
fn pool(project: &str) -> Result<()> {
    require(
        query(project, "storage-pools/fast")?["driver"] == "zfs",
        "fast must use ZFS",
    )
}
fn validate_instance(
    instance: &Value,
    project: &str,
    instance_name: &str,
    spec: &Spec,
) -> Result<()> {
    let config = &instance["expanded_config"];
    require(
        instance["name"] == instance_name
            && instance["type"] == "container"
            && instance["ephemeral"] == false
            && config["user.service.project"] == project
            && config["security.privileged"] == "false"
            && config["security.nesting"] == if spec.nesting { "true" } else { "false" }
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
    require(
        devices.len() == spec.volumes.len() + 2,
        "expected only root, declared persistence and one network device",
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
            "root" => require(
                d["type"] == "disk"
                    && d["path"] == "/"
                    && d["pool"] == "fast"
                    && keys.is_subset(&BTreeSet::from(["type", "path", "pool", "size"])),
                "invalid root device",
            )?,
            "persist" | "persist-data" => require(
                d["type"] == "disk"
                    && spec.volumes.contains_key(key)
                    && d["path"] == format!("/{key}")
                    && (d["pool"] == "fast" || key == "persist-data" && d["pool"] == "bulk")
                    && d["source"] == format!("{instance_name}-{key}")
                    && keys == BTreeSet::from(["type", "path", "pool", "source"]),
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
fn instance(project: &str, name: &str, spec: &Spec) -> Result<Value> {
    let value = query(project, &format!("instances/{name}"))?;
    validate_instance(&value, project, name, spec)?;
    storage::read(project, name, &value)?;
    Ok(value)
}
fn healthy(project: &str, name: &str, spec: &Spec) -> Result<()> {
    for _ in 0..60 {
        let mut ok = true;
        for argv in &spec.health {
            let result = incus(project)
                .args(["exec", name, "--"])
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
fn set(project: &str, name: &str, values: &[String]) -> Result<()> {
    execute(incus(project).args(["config", "set", name]).args(values))
}
fn create(config: &Config, project: &str, name: &str, fingerprint: &str) -> Result<()> {
    let (spec, kind, revision) = timed(
        &format!("reading local image definition for {project}/{name}"),
        || image_spec(config, project, fingerprint),
    )?;
    progress(&format!(
        "creating {project}/{name} from {kind} revision {revision}"
    ));
    pool(project)?;
    storage::pools(project, &spec.volumes)?;
    storage::check_create(project, &spec.volumes, &spec.root_size)?;
    // Listing positively establishes absence; a permission/network error cannot mean "new".
    let instances = query(project, "instances")?;
    require(
        !instances
            .as_array()
            .ok_or("invalid instances list")?
            .iter()
            .any(|v| {
                v.as_str()
                    .is_some_and(|s| s.split('?').next() == Some(&format!("/1.0/instances/{name}")))
            }),
        "instance already exists",
    )?;
    for (role, volume) in &spec.volumes {
        storage::absent(project, &volume.pool, &format!("{name}-{role}"))?;
    }
    for (role, volume) in &spec.volumes {
        execute(incus(project).args([
            "storage",
            "volume",
            "create",
            &volume.pool,
            &format!("{name}-{role}"),
            "--type",
            "filesystem",
            "zfs.block_mode=false",
            "zfs.use_refquota=false",
            &format!("size={}", volume.size),
        ]))?;
    }
    timed(
        &format!("initializing Incus root for {project}/{name}"),
        || {
            execute(incus(project).args([
                "init",
                fingerprint,
                name,
                "--profile",
                &spec.profile,
                "-d",
                "root,pool=fast",
                "-d",
                &format!("root,size={}", spec.root_size),
                "-c",
                "security.privileged=false",
                "-c",
                &format!("security.nesting={}", spec.nesting),
                "-c",
                "security.guestapi=true",
                "-c",
                "snapshots.schedule=",
                "-c",
                &format!("limits.cpu={}", spec.cpu),
                "-c",
                &format!("limits.memory={}", spec.memory),
                "-c",
                &format!("user.service.project={project}"),
                "-c",
                &format!("user.service.kind={kind}"),
            ]))
        },
    )?;
    for (role, volume) in &spec.volumes {
        execute(incus(project).args([
            "config",
            "device",
            "add",
            name,
            role,
            "disk",
            &format!("pool={}", volume.pool),
            &format!("source={name}-{role}"),
            &format!("path=/{role}"),
        ]))?;
    }
    instance(project, name, &spec)?;
    timed(&format!("starting {project}/{name}"), || {
        execute(incus(project).args(["start", name]))
    })?;
    progress(&format!(
        "initializing persistent state for {project}/{name}"
    ));
    // The packaged guard refuses application startup until this empty volume is initialized.
    let mut ready = false;
    for _ in 0..30 {
        if incus(project)
            .args([
                "exec",
                name,
                "--",
                "/run/current-system/sw/bin/test",
                "-x",
                "/run/current-system/sw/bin/guest-state",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    require(ready, "guest state executable did not become available")?;
    execute(incus(project).args([
        "exec",
        name,
        "--",
        "/run/current-system/sw/bin/guest-state",
        "prepare",
        "--initialize",
    ]))?;
    timed(
        &format!("restarting {project}/{name} after initialization"),
        || execute(incus(project).args(["restart", name, "--timeout", "120"])),
    )?;
    timed(&format!("checking health of {project}/{name}"), || {
        healthy(project, name, &spec)
    })?;
    set(
        project,
        name,
        &[format!("user.service.revision={revision}")],
    )?;
    println!("Created {project}/{name} from image {fingerprint} (revision {revision}); enroll credentials with enroll-service in its console.");
    Ok(())
}
struct Operation {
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
    let (old_spec, old_kind, old_revision) = previous_image_spec(config, project, name, old_image)?;
    let old = instance(project, name, &old_spec)?;
    require(
        old["config"]["user.service.kind"] == old_kind
            && old["config"]["user.service.revision"] == old_revision,
        "current root image/revision is not retained or does not match",
    )?;
    require(
        old["status"] == "Running" || action == "rollback" && old["status"] == "Stopped",
        "rotation requires a running service; rollback requires a running or stopped service",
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
        let (spec, kind, revision) = image_spec(config, project, target)?;
        require(kind == old_kind, "rotation must retain the service kind")?;
        let plan = StoragePlan::new(action, project, name, &old, target, &spec.volumes)?;
        (spec, revision, plan)
    };
    validate_instance(&old, project, name, &spec)?;
    // Use one action name for the plan and its subsequently locked execution.
    plan.operation = action.into();
    if action == "rotate" {
        plan.resources = Some(resource_plan(
            project,
            name,
            &plan.target_image,
            &spec,
            &old,
        )?);
    }
    Ok(Operation {
        spec,
        revision,
        plan,
    })
}
struct Approvals<'a> {
    token: Option<&'a str>,
    backup_source: Option<&'a BackupSource>,
}
fn apply_operation(
    config: &Config,
    project: &str,
    name: &str,
    action: &str,
    target: &str,
    approvals: Approvals<'_>,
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
        let point = std::env::var("INCUS_BACKUP_RECOVERY_POINT")
            .map_err(|_| "fresh verified backup receipt is missing")?;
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
        timed(&format!("gracefully stopping {project}/{name}"), || {
            execute(incus(project).args(["stop", name, "--timeout", "120"]))
        })?;
    }
    require(
        query(project, &format!("instances/{name}"))?["status"] == "Stopped",
        "guest did not stop cleanly",
    )?;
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
        storage::restore(&op.plan, target, &retention)?;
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
    if action == "rotate" {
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
        "recover"
    } else {
        action
    };
    println!("Completed {action} for {project}/{name}; retained {point}, all persistence snapshots and previous image {}. Retained source volumes require explicit operator cleanup after the recovery window.", op.plan.source.image);
    Ok(())
}
fn run(mut args: Vec<String>) -> Result<()> {
    require(
        unsafe { libc::geteuid() } == 0,
        "run deploy-guest as root on the Incus host",
    )?;
    let locked = args.first().is_some_and(|s| s == "--locked");
    if locked {
        args.remove(0);
    }
    let backup_source: Option<BackupSource> =
        if locked && args.first().is_some_and(|s| s == "--backup-source") {
            require(args.len() >= 2, "missing internal backup source")?;
            args.remove(0);
            Some(serde_json::from_str(&args.remove(0))?)
        } else {
            None
        };
    let approval = if locked && args.first().is_some_and(|s| s == "--approval") {
        require(args.len() >= 2, "missing internal approval")?;
        args.remove(0);
        let token = args.remove(0);
        require(hex(&token, &[64]), "invalid internal approval")?;
        Some(token)
    } else {
        None
    };
    let prepared = if locked && args.first().is_some_and(|s| s == "--prepared-import") {
        require(args.len() >= 2, "missing staged import")?;
        args.remove(0);
        Some(serde_json::from_str(&args.remove(0))?)
    } else {
        None
    };
    let yes_option = args
        .last()
        .filter(|s| matches!(s.as_str(), "--yes-resources" | "--yes-data-loss"))
        .cloned();
    if let Some(option) = &yes_option {
        require(
            !locked
                && args.first().is_some_and(|action| {
                    (action == "rotate" && option == "--yes-resources")
                        || (matches!(action.as_str(), "rollback" | "remove")
                            && option == "--yes-data-loss")
                }),
            "invalid confirmation option",
        )?;
        args.pop();
    }
    require(args.len() >= 3, "usage: deploy-guest remove PROJECT NAME [--yes-data-loss] | import PROJECT RUN_ID | create PROJECT NAME IMAGE | rotate PROJECT NAME IMAGE [--yes-resources] | recover PROJECT [NAME [POINT]] [--yes-data-loss] [--plan] [--replacement-image FINGERPRINT]")?;
    let action = &args[0];
    let project = &args[1];
    require(
        matches!(project.as_str(), "prod" | "test"),
        "project must be prod or test",
    )?;
    require(
        matches!(
            action.as_str(),
            "import" | "create" | "rotate" | "rollback" | "remove"
        ) && args.len()
            == if action == "import" || action == "remove" {
                3
            } else {
                4
            },
        "invalid command arguments",
    )?;
    if action == "import" {
        require(
            !args[2].is_empty() && args[2].bytes().all(|b| b.is_ascii_digit()),
            "RUN_ID must be the numeric ID from the GitHub Actions URL",
        )?;
    } else {
        require(name(&args[2]), "invalid instance name")?;
    }
    if !locked && matches!(action.as_str(), "create" | "rotate") {
        args[3] = resolve_image(project, &args[3])?;
    }
    let action = &args[0];
    let project = &args[1];
    let config: Config = serde_json::from_slice(&fs::read("/etc/deploy-guest.json")?)?;
    require(
        config.repository.split('/').count() == 2
            && config
                .repository
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
            && config.checkout.is_absolute(),
        "invalid deployment configuration",
    )?;
    if !locked {
        let mut lock = cmd("backup-guests");
        lock.arg("with-lock");
        if matches!(action.as_str(), "import" | "create" | "rotate" | "rollback") {
            lock.arg("--wait");
        }
        // Keep verified files private and alive until the synchronous worker exits.
        let import_temp = (action == "import").then(Temp::new).transpose()?;
        let prepared = import_temp
            .as_ref()
            .map(|temp| prepare_import(&config, &args[2], temp))
            .transpose()?;
        let mut expected = None;
        let mut approved = None;
        if action == "remove" {
            let plan = remove::plan(&config, project, &args[2])?;
            confirm_changes(&plan.summary(), "remove", yes_option.is_some())?;
            approved = Some(plan.token()?);
            if project == "prod" {
                expected = Some(plan.source);
                lock.args(["--backup-stopped", &args[2]]);
            }
        }
        if action == "rotate" || action == "rollback" {
            let op = timed(
                &format!("planning {action} for {project}/{}", args[2]),
                || {
                    let op = operation(&config, project, &args[2], action, &args[3])?;
                    op.plan.check()?;
                    Ok(op)
                },
            )?;
            confirm_operation(&op.plan, yes_option.is_some())?;
            approved = Some(op.plan.token()?);
            if project == "prod" {
                expected = Some(op.plan.source);
                let since = stamp()?.to_string();
                let unit = format!("backup-guests-service@{}.service", args[2]);
                timed(
                    &format!("running required off-host backup via {unit}"),
                    || execute(cmd("systemctl").args(["start", &unit])),
                )?;
                lock.args(["--require-backup", &args[2], &since]);
            }
        }
        lock.arg("--").arg(std::env::current_exe()?).arg("--locked");
        if let Some(source) = expected {
            lock.arg("--backup-source")
                .arg(serde_json::to_string(&source)?);
        }
        if let Some(token) = approved {
            lock.arg("--approval").arg(token);
        }
        if let Some(prepared) = prepared {
            lock.arg("--prepared-import")
                .arg(serde_json::to_string(&prepared)?);
        }
        return execute(lock.args(args));
    }
    let parent = fs::read_link(format!("/proc/{}/exe", unsafe { libc::getppid() }))?;
    require(
        parent
            .file_name()
            .is_some_and(|n| n == "backup-guests" || n == ".backup-guests-wrapped"),
        "internal worker requires the backup-guests lock supervisor",
    )?;
    match action.as_str() {
        "import" => publish_import(&config, project, prepared.ok_or("missing staged import")?),
        "create" => create(&config, project, &args[2], &args[3]),
        "remove" => remove::apply(
            &config,
            project,
            &args[2],
            approval.as_deref(),
            backup_source.as_ref(),
        ),
        "rotate" | "rollback" => apply_operation(
            &config,
            project,
            &args[2],
            action,
            &args[3],
            Approvals {
                token: approval.as_deref(),
                backup_source: backup_source.as_ref(),
            },
        ),
        _ => unreachable!(),
    }
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("recover" | "--restore-worker") => restore::run(&args),
        Some("import" | "create" | "rotate" | "remove" | "--locked") => run(args),
        _ => Err("usage: deploy-guest import | create | rotate | recover | remove".into()),
    };
    if let Err(e) = result {
        eprintln!("deploy-guest: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_confirmation_defaults_to_no_and_accepts_only_yes() {
        use std::io::Read;
        use std::os::fd::{AsRawFd, FromRawFd};
        if let Ok(marker) = std::env::var("SERVICE_DEPLOY_CONFIRM_TEST") {
            let action = std::env::var("SERVICE_DEPLOY_CONFIRM_ACTION").unwrap();
            if confirm_changes(
                "Storage changes; capacity available; DATA-LOSS WARNING\n",
                &action,
                false,
            )
            .is_ok()
            {
                fs::write(marker, "approved").unwrap();
            }
            return;
        }
        let work = Temp(std::env::temp_dir().join(format!(
            "confirmation-test-{}-{}",
            std::process::id(),
            stamp().unwrap()
        )));
        fs::create_dir(&work.0).unwrap();
        for action in ["rotate", "recover"] {
            for answer in ["", "n", "no", "sure", "Y", "yes"] {
                let marker = work.0.join("approved");
                let (mut master, mut slave) = (-1, -1);
                assert_eq!(
                    unsafe {
                        libc::openpty(
                            &mut master,
                            &mut slave,
                            std::ptr::null_mut(),
                            std::ptr::null(),
                            std::ptr::null(),
                        )
                    },
                    0
                );
                let mut terminal = unsafe { File::from_raw_fd(master) };
                let slave = unsafe { File::from_raw_fd(slave) };
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "tests::terminal_confirmation_defaults_to_no_and_accepts_only_yes",
                        "--nocapture",
                    ])
                    .env("SERVICE_DEPLOY_CONFIRM_TEST", &marker)
                    .env("SERVICE_DEPLOY_CONFIRM_ACTION", action)
                    .stdin(slave.try_clone().unwrap())
                    .stdout(slave.try_clone().unwrap())
                    .stderr(slave)
                    .spawn()
                    .unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let mut output = String::new();
                while !output.contains("[y/N]") && std::time::Instant::now() < deadline {
                    let mut poll = libc::pollfd {
                        fd: terminal.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if unsafe { libc::poll(&mut poll, 1, 100) } > 0 {
                        let mut buffer = [0; 1024];
                        match terminal.read(&mut buffer) {
                            Ok(n) if n > 0 => {
                                output.push_str(&String::from_utf8_lossy(&buffer[..n]))
                            }
                            _ => break,
                        }
                    }
                }
                if !output.contains("[y/N]") {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("missing confirmation prompt: {output}");
                }
                assert!(
                    output.contains("capacity available") && output.contains("DATA-LOSS WARNING"),
                    "{output}"
                );
                assert!(output.contains(&format!("and {action}?")), "{output}");
                writeln!(terminal, "{answer}").unwrap();
                assert!(child.wait().unwrap().success());
                assert_eq!(
                    marker.exists(),
                    matches!(answer, "Y" | "yes"),
                    "answer {answer:?}"
                );
                if marker.exists() {
                    fs::remove_file(&marker).unwrap();
                }
            }
        }
    }

    #[test]
    fn image_aliases_are_local_and_allow_timestamp_names() {
        for alias in [
            "paperless-20261210T212231",
            "t3code-20261210T212231-901825349Z-af3c94c4",
            "release_1.0",
        ] {
            assert!(image_alias(alias), "{alias}");
        }
        for alias in [
            "",
            "remote:image",
            "../image",
            "/image",
            "a?project=prod",
            "a#b",
            "a b",
            "-image",
            "ä",
        ] {
            assert!(!image_alias(alias), "{alias}");
        }
        assert!(!image_alias(&"a".repeat(256)));
        // Full fingerprints remain usable without any alias lookup.
        let fingerprint = "a".repeat(64);
        assert_eq!(resolve_image("test", &fingerprint).unwrap(), fingerprint);
    }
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
    fn rejects_untrusted_artifact_paths_and_missing_checksums() {
        let good="metadata.tar.xz\nrootfs.tar.xz\nSHA256SUMS\nsource-revision.txt\nflake.lock\nrelease.txt\n";
        let files = archive_files(good).unwrap();
        for suffix in ["../root/.ssh/authorized_keys\n", "release.txt\n", "dir/\n"] {
            assert!(archive_files(&format!("{good}{suffix}")).is_err());
        }
        let sums = files
            .iter()
            .filter(|f| *f != "SHA256SUMS")
            .map(|f| format!("{}  {f}\n", "a".repeat(64)))
            .collect::<String>();
        assert!(checksums(&sums, &files).is_ok());
        assert!(checksums("", &files).is_err());
        assert!(checksums(&format!("{sums}{}  ../escape\n", "a".repeat(64)), &files).is_err());
        assert!(checksums(&format!("{sums}{sums}"), &files).is_err());
    }
    #[test]
    fn only_successful_main_builds_are_accepted() {
        let good = json!({"status":"completed","conclusion":"success","head_branch":"main","head_sha":"a".repeat(40),"path":".github/workflows/build-guest.yml","event":"workflow_dispatch"});
        assert!(run_revision(&good).is_ok());
        for (key, value) in [
            ("head_branch", "feature"),
            ("event", "pull_request"),
            ("conclusion", "failure"),
            ("path", "other.yml"),
            ("head_sha", "main"),
        ] {
            let mut bad = good.clone();
            bad[key] = json!(value);
            assert!(run_revision(&bad).is_err());
        }
    }
    #[test]
    fn detects_service_from_artifact_name_and_revision() {
        let revision = "a".repeat(40);
        assert_eq!(
            artifact_kind(&format!("t3code-{revision}"), &revision).unwrap(),
            "t3code"
        );
        assert_eq!(
            artifact_kind(&format!("reference-container-{revision}"), &revision).unwrap(),
            "reference-container"
        );
        assert!(artifact_kind(&format!("t3code-{revision}"), &"b".repeat(40)).is_err());
        assert!(artifact_kind(&format!("bad name-{revision}"), &revision).is_err());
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
