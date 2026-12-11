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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    persist_size: String,
    #[serde(default)]
    persist_data_size: Option<String>,
    nesting: bool,
    cpu: String,
    memory: String,
    health: Vec<Vec<String>>,
}
impl Spec {
    fn volumes(&self) -> Vec<(&str, &str)> {
        let mut volumes = vec![("persist", self.persist_size.as_str())];
        if let Some(size) = &self.persist_data_size {
            volumes.push(("persist-data", size.as_str()));
        }
        volumes
    }
}
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BackupSource {
    uuid: String,
    generation: String,
    image: String,
    revision: String,
}
impl BackupSource {
    fn read(instance: &Value) -> Result<Self> {
        let config = &instance["config"];
        let required = |key: &str| -> Result<String> {
            Ok(config[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("missing current root identity")?
                .into())
        };
        Ok(Self {
            uuid: required("volatile.uuid")?,
            generation: required("volatile.uuid.generation")?,
            image: required("volatile.base_image")?,
            revision: required("user.service.revision")?,
        })
    }
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ResourceChange {
    resource: String,
    before: String,
    after: String,
}
#[derive(Deserialize, Serialize, PartialEq, Eq)]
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
    name: &str,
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
    for (role, size) in spec.volumes() {
        let volume = query(
            project,
            &format!("storage-pools/fast/volumes/custom/{name}-{role}"),
        )?;
        add(role, &volume["config"]["size"], size)?;
    }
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
fn confirm_resources(plan: &ResourcePlan, yes: bool) -> Result<()> {
    if plan.changes.is_empty() {
        return Ok(());
    }
    progress("deployment resource changes:");
    for c in &plan.changes {
        eprintln!(
            "  {}: {} -> {}",
            c.resource,
            if c.before.is_empty() {
                "unlimited"
            } else {
                &c.before
            },
            c.after
        );
    }
    if yes {
        return Ok(());
    }
    require(
        io::stdin().is_terminal(),
        "resource mismatch needs a terminal or explicit --yes-resources approval",
    )?;
    eprint!("Apply these changes and rotate? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    require(
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        "rotation declined; no backup or resource changes started",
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
            "/var/tmp/service-deploy-{}-{}",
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
    eprintln!("service-deploy: {message}");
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
fn import_artifact(
    config: &Config,
    project: &str,
    expected_kind: Option<&str>,
    run: &str,
) -> Result<()> {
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
                && a["name"].as_str().is_some_and(|artifact_name| {
                    artifact_kind(artifact_name, revision)
                        .is_ok_and(|kind| expected_kind.is_none_or(|expected| kind == expected))
                })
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
        "origin",
        revision,
    ]))?;
    spec(config, &kind, revision)?; // Exact Git definition must already be available locally.
    let temp = Temp::new()?;
    let id = artifact["id"].as_u64().ok_or("invalid artifact ID")?;
    let digest = artifact["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .ok_or("GitHub artifact digest is missing")?;
    require(hex(digest, &[64]), "invalid GitHub artifact digest")?;
    progress(&format!("downloading artifact {id}"));
    let zip = temp.0.join("artifact.zip");
    execute(gh(config, &format!("actions/artifacts/{id}/zip"))?.stdout(File::create(&zip)?))?;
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
    let alias = format!("{kind}-{}", utc_timestamp()?);
    let aliases = query(project, "images/aliases?recursion=1")?;
    require(
        !aliases.as_array().ok_or("invalid image alias list")?.iter().any(|entry| entry["name"] == alias),
        "image alias already exists for this second; retry import later (existing aliases are never overwritten)",
    )?;
    progress(&format!(
        "importing verified {kind} image into Incus project {project}"
    ));
    execute(
        incus(project)
            .args(["image", "import"])
            .arg(temp.0.join(metadata))
            .arg(temp.0.join("rootfs.tar.xz"))
            .args(["--alias", &alias]),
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
        ("revision", revision),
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
    Ok(()) // RAII removes downloads; Incus owns the retained image.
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
             \nRestore that exact image and confirm its fingerprint before retrying rotation."
        ))
        .into()
    })
}
fn validate_previous_image(
    config: &Config,
    project: &str,
    name: &str,
    fingerprint: &str,
    expected_kind: &str,
    expected_revision: &str,
) -> Result<()> {
    let (previous_spec, kind, revision) = previous_image_spec(config, project, name, fingerprint)?;
    if kind != expected_kind || revision != expected_revision {
        return Err(std::io::Error::other(format!(
            "previous root image {fingerprint} for {project}/{name} identifies {kind} revision {revision}, but the instance records {expected_kind} revision {expected_revision}. Rotation is blocked. Verify the instance and image with `sudo incus config show {name} --project {project}` and `sudo incus image info {fingerprint} --project {project}`, then restore the exact matching image before retrying."
        ))
        .into());
    }
    // The deployed devices must also match the retained root's declaration.
    // Otherwise a manually attached second volume could be silently adopted
    // by a new image that happens to declare that topology.
    instance(project, name, &previous_spec)?;
    Ok(())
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
        devices.len() == 2 + spec.volumes().len(),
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
                    && spec.volumes().iter().any(|(role, _)| role == key)
                    && d["path"] == format!("/{key}")
                    && d["pool"] == "fast"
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
            && spec
                .volumes()
                .iter()
                .all(|(role, _)| devices.contains_key(*role)),
        "missing canonical devices",
    )
}
fn instance(project: &str, name: &str, spec: &Spec) -> Result<Value> {
    let value = query(project, &format!("instances/{name}"))?;
    validate_instance(&value, project, name, spec)?;
    for (role, _) in spec.volumes() {
        let volume = query(
            project,
            &format!("storage-pools/fast/volumes/custom/{name}-{role}"),
        )?;
        require(
            volume["content_type"] == "filesystem"
                && volume["config"]["zfs.block_mode"]
                    .as_str()
                    .unwrap_or("false")
                    == "false"
                && volume["used_by"] == json!([format!("/1.0/instances/{name}?project={project}")]),
            "persistence must be an exclusive filesystem volume",
        )?;
    }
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
    let (spec, kind, revision) = image_spec(config, project, fingerprint)?;
    progress(&format!(
        "creating {project}/{name} from {kind} revision {revision}"
    ));
    pool(project)?;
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
    let volumes = query(project, "storage-pools/fast/volumes/custom?recursion=1")?;
    require(
        !volumes
            .as_array()
            .ok_or("invalid volume list")?
            .iter()
            .any(|v| {
                spec.volumes()
                    .iter()
                    .any(|(role, _)| v["name"] == format!("{name}-{role}"))
            }),
        "persistence volume already exists",
    )?;
    for (role, size) in spec.volumes() {
        execute(incus(project).args([
            "storage",
            "volume",
            "create",
            "fast",
            &format!("{name}-{role}"),
            "--type",
            "filesystem",
            "zfs.block_mode=false",
            &format!("size={size}"),
        ]))?;
    }
    progress(&format!("created persistence volume for {project}/{name}"));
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
    ]))?;
    for (role, _) in spec.volumes() {
        execute(incus(project).args([
            "config",
            "device",
            "add",
            name,
            role,
            "disk",
            "pool=fast",
            &format!("source={name}-{role}"),
            &format!("path=/{role}"),
        ]))?;
    }
    instance(project, name, &spec)?;
    execute(incus(project).args(["start", name]))?;
    progress(&format!(
        "starting {project}/{name} and initializing persistent state"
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
                "/run/current-system/sw/bin/service-enroll",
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
    require(
        ready,
        "guest enrollment executable did not become available",
    )?;
    execute(incus(project).args([
        "exec",
        name,
        "--",
        "/run/current-system/sw/bin/service-enroll",
        "initialize",
    ]))?;
    execute(incus(project).args(["restart", name, "--timeout", "120"]))?;
    progress(&format!("checking health of {project}/{name}"));
    healthy(project, name, &spec)?;
    set(
        project,
        name,
        &[format!("user.service.revision={revision}")],
    )?;
    println!("Created {project}/{name} from image {fingerprint} (revision {revision}); enroll credentials with service-enroll in its console.");
    Ok(())
}
fn rotate(
    config: &Config,
    project: &str,
    name: &str,
    fingerprint: &str,
    backup_source: Option<&BackupSource>,
    approved: &ResourcePlan,
) -> Result<()> {
    let (spec, kind, revision) = image_spec(config, project, fingerprint)?;
    progress(&format!(
        "preparing {project}/{name} rotation to {kind} revision {revision}"
    ));
    pool(project)?;
    let old = instance(project, name, &spec)?;
    require(
        resource_plan(project, name, fingerprint, &spec, &old)? == *approved,
        "approved resource plan or instance identity changed; inspect and retry rotation",
    )?;
    let backup_point = if project == "prod" {
        require(
            backup_source.is_some_and(|source| {
                BackupSource::read(&old).is_ok_and(|current| current == *source)
            }),
            "root identity changed while obtaining the backup; retry rotation",
        )?;
        let point = std::env::var("INCUS_BACKUP_RECOVERY_POINT")
            .map_err(|_| "fresh verified backup receipt is missing")?;
        require(point.starts_with("incus-backup-"), "invalid backup receipt")?;
        Some(point)
    } else {
        None
    };
    require(
        old["status"] == "Running" && old["config"]["user.service.kind"] == kind,
        "rotation requires a running instance of the same service kind",
    )?;
    require(
        query(project, &format!("instances/{name}/snapshots"))?
            .as_array()
            .is_some_and(Vec::is_empty),
        "manual instance snapshots block rebuild",
    )?;
    let old_image = old["config"]["volatile.base_image"]
        .as_str()
        .ok_or("missing previous image fingerprint")?;
    let old_revision = old["config"]["user.service.revision"]
        .as_str()
        .ok_or("instance is missing its recorded service revision")?;
    validate_previous_image(config, project, name, old_image, &kind, old_revision)?;
    if let Some(point) = &backup_point {
        progress(&format!("verified fresh backup {point}"));
        set(
            project,
            name,
            &[format!("user.service.backup-point={point}")],
        )?;
    }
    let point = format!("pre-upgrade-{}", stamp()?);
    // Recovery association belongs to the instance; the shared journal records interruptions.
    set(
        project,
        name,
        &[
            format!("user.service.previous-image={old_image}"),
            format!("user.service.recovery-point={point}"),
        ],
    )?;
    execute(incus(project).args(["stop", name, "--timeout", "120"]))?;
    require(
        query(project, &format!("instances/{name}"))?["status"] == "Stopped",
        "guest did not stop cleanly",
    )?;
    for (role, _) in spec.volumes() {
        execute(incus(project).args([
            "storage",
            "volume",
            "snapshot",
            "create",
            "--no-expiry",
            "fast",
            &format!("{name}-{role}"),
            &point,
            "--description",
            &format!("service={kind} revision={old_revision} image={old_image}"),
        ]))?;
        let snapshot_path =
            format!("storage-pools/fast/volumes/custom/{name}-{role}/snapshots/{point}");
        let snapshot = query(project, &snapshot_path)?;
        let description = format!(
            "service={kind} revision={old_revision} image={old_image} backup={}",
            backup_point.as_deref().unwrap_or("test-only")
        );
        // Persist and read back the pairing explicitly; do not assume the snapshot
        // create CLI retained its optional description on every Incus version.
        execute(cmd("incus").args(["--force-local", "query", "--request", "PUT", "--wait",
        &format!("/1.0/{snapshot_path}?project={project}"), "--data",
        &json!({"description": description, "expires_at": "0001-01-01T00:00:00Z", "config": snapshot["config"]}).to_string()]))?;
        let snapshot = query(project, &snapshot_path)?;
        require(
            snapshot["description"] == description
                && snapshot["expires_at"] == "0001-01-01T00:00:00Z",
            "recovery snapshot pairing or retention could not be verified",
        )?;
    }
    apply_resources(project, name, approved)?;
    execute(incus(project).args(["rebuild", fingerprint, name]))?;
    progress(&format!(
        "rebuilt {project}/{name}; starting and checking service health"
    ));
    execute(incus(project).args(["start", name]))?;
    instance(project, name, &spec)?;
    healthy(project, name, &spec)?;
    set(
        project,
        name,
        &[format!("user.service.revision={revision}")],
    )?;
    println!("Rotated {project}/{name} to image {fingerprint} (revision {revision}); retained recovery point {point} and previous image {old_image}. Verify credentials/UI and keep both through the recovery window.");
    Ok(())
}
fn run() -> Result<()> {
    require(
        unsafe { libc::geteuid() } == 0,
        "run service-deploy as root on the Incus host",
    )?;
    let mut args: Vec<String> = std::env::args().skip(1).collect();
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
    let approved: Option<ResourcePlan> =
        if locked && args.first().is_some_and(|s| s == "--resource-plan") {
            require(args.len() >= 2, "missing internal resource plan")?;
            args.remove(0);
            Some(serde_json::from_str(&args.remove(0))?)
        } else {
            None
        };
    let yes_resources = args.last().is_some_and(|s| s == "--yes-resources");
    if yes_resources {
        args.pop();
    }
    require(
        !yes_resources || (!locked && args.first().is_some_and(|s| s == "rotate")),
        "--yes-resources is only valid for public rotate",
    )?;
    require(
        args.len() >= 3
            && args.first().is_some_and(|action| {
                matches!(action.as_str(), "import" | "create" | "rotate")
            }),
        "usage: service-deploy restore prod [NAME [ARCHIVE]] [--plan] [--replacement-image FINGERPRINT] | import PROJECT RUN_ID | create PROJECT NAME IMAGE | rotate PROJECT NAME IMAGE [--yes-resources]\nIMAGE is a local alias or full fingerprint. RUN_ID is the number after /runs/ in the GitHub Actions URL (not the job ID).",
    )?;
    let action = &args[0];
    let project = &args[1];
    require(
        matches!(project.as_str(), "prod" | "test"),
        "project must be prod or test",
    )?;
    require(
        args.len() == (if action == "import" { 3 } else { 4 }),
        "invalid number of arguments",
    )?;
    match action.as_str() {
        "import" => require(
            !args[2].is_empty() && args[2].bytes().all(|b| b.is_ascii_digit()),
            "RUN_ID must be the numeric ID from the GitHub Actions URL",
        )?,
        "create" | "rotate" => require(name(&args[2]), "invalid instance name")?,
        _ => unreachable!(),
    }
    // Resolve exactly once, before resource approval, backup or locking. Pass
    // only the fingerprint to the worker so alias changes cannot retarget it.
    if !locked && action != "import" {
        args[3] = resolve_image(project, &args[3])?;
    }
    let action = &args[0];
    let project = &args[1];
    let config: Config = serde_json::from_slice(&fs::read("/etc/service-deployment.json")?)?;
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
        let approved = if action == "rotate" {
            let (spec, kind, _) = image_spec(&config, project, &args[3])?;
            let old = instance(project, &args[2], &spec)?;
            require(
                old["status"] == "Running" && old["config"]["user.service.kind"] == kind,
                "rotation requires a running instance of the same service kind",
            )?;
            let source = BackupSource::read(&old)?;
            validate_previous_image(
                &config,
                project,
                &args[2],
                &source.image,
                &kind,
                &source.revision,
            )?;
            let plan = resource_plan(project, &args[2], &args[3], &spec, &old)?;
            confirm_resources(&plan, yes_resources)?;
            Some(plan)
        } else {
            None
        };
        let mut lock = cmd("incus-backup");
        lock.arg("with-lock");
        let mut expected = None;
        if action == "rotate" && project == "prod" {
            // Validate before invoking the credential-bearing backup unit. The
            // existing unit owns its credentials and verifies uploaded Borg data.
            let (spec, kind, _) = image_spec(&config, project, &args[3])?;
            let old = instance(project, &args[2], &spec)?;
            require(
                old["status"] == "Running",
                "rotation requires a running service",
            )?;
            let source = BackupSource::read(&old)?;
            require(
                approved.as_ref().is_some_and(|plan| plan.source == source),
                "instance identity changed after resource approval",
            )?;
            validate_previous_image(
                &config,
                project,
                &args[2],
                &source.image,
                &kind,
                &source.revision,
            )?;
            expected = Some(source);
            let since = stamp()?.to_string();
            progress(&format!(
                "requesting a fresh verified backup for {project}/{} before rotation",
                args[2]
            ));
            execute(cmd("systemctl").args([
                "start",
                &format!("incus-backup-service@{}.service", args[2]),
            ]))?;
            lock.args(["--require-backup", &args[2], &since]);
        }
        lock.arg("--").arg(std::env::current_exe()?).arg("--locked");
        if let Some(source) = expected {
            lock.arg("--backup-source")
                .arg(serde_json::to_string(&source)?);
        }
        if let Some(plan) = approved {
            lock.arg("--resource-plan")
                .arg(serde_json::to_string(&plan)?);
        }
        return execute(lock.args(args));
    }
    let parent = fs::read_link(format!("/proc/{}/exe", unsafe { libc::getppid() }))?;
    require(
        parent.file_name().is_some_and(|n| n == "incus-backup"),
        "internal worker requires the incus-backup lock supervisor",
    )?;
    match action.as_str() {
        "import" => import_artifact(&config, project, None, &args[2]),
        "create" => create(&config, project, &args[2], &args[3]),
        "rotate" => rotate(
            &config,
            project,
            &args[2],
            &args[3],
            backup_source.as_ref(),
            approved.as_ref().ok_or("missing approved resource plan")?,
        ),
        _ => unreachable!(),
    }
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = if args
        .first()
        .is_some_and(|s| s == "restore" || s == "--restore-worker")
    {
        restore::run(&args)
    } else {
        run()
    };
    if let Err(e) = result {
        eprintln!("service-deploy: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let spec:Spec=serde_json::from_value(json!({"schema":1,"instance_type":"container","profile":"default","root_size":"1GiB","persist_size":"1GiB","nesting":true,"cpu":"1","memory":"1GiB","health":[["/bin/true"]]})).unwrap();
        let mut instance = json!({"name":"demo","type":"container","ephemeral":false,"expanded_config":{"user.service.project":"test","security.privileged":"false","security.nesting":"true","security.guestapi":"true"},"expanded_devices":{"root":{"type":"disk","path":"/","pool":"fast"},"persist":{"type":"disk","path":"/persist","pool":"fast","source":"demo-persist"},"eth0":{"type":"nic","name":"eth0","network":"incusbr0"}}});
        assert!(validate_instance(&instance, "test", "demo", &spec).is_ok());
        instance["expanded_devices"]["persist"]["source"] = json!("/persist/host");
        assert!(validate_instance(&instance, "test", "demo", &spec).is_err());
        instance["expanded_devices"]["persist"]["source"] = json!("demo-persist");
        instance["expanded_config"]["security.privileged"] = json!("true");
        assert!(validate_instance(&instance, "test", "demo", &spec).is_err());
    }
    #[test]
    fn secondary_volume_is_required_exclusive_and_canonical() {
        let spec: Spec = serde_json::from_value(json!({"schema":1,"instance_type":"container","profile":"default","root_size":"1GiB","persist_size":"1GiB","persist_data_size":"2GiB","nesting":false,"cpu":"1","memory":"1GiB","health":[["/bin/true"]]})).unwrap();
        let mut instance = json!({"name":"demo","type":"container","ephemeral":false,"expanded_config":{"user.service.project":"test","security.privileged":"false","security.nesting":"false","security.guestapi":"true"},"expanded_devices":{"root":{"type":"disk","path":"/","pool":"fast"},"persist":{"type":"disk","path":"/persist","pool":"fast","source":"demo-persist"},"persist-data":{"type":"disk","path":"/persist-data","pool":"fast","source":"demo-persist-data"},"eth0":{"type":"nic","name":"eth0","network":"incusbr0"}}});
        assert!(validate_instance(&instance, "test", "demo", &spec).is_ok());
        for (key, value) in [
            ("source", "other-persist-data"),
            ("pool", "bulk"),
            ("path", "/data"),
            ("dependent", "true"),
        ] {
            let mut bad = instance.clone();
            bad["expanded_devices"]["persist-data"][key] = json!(value);
            assert!(validate_instance(&bad, "test", "demo", &spec).is_err());
        }
        instance["expanded_devices"]
            .as_object_mut()
            .unwrap()
            .remove("persist-data");
        assert!(validate_instance(&instance, "test", "demo", &spec).is_err());
    }
}
