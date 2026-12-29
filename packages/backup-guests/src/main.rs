mod automatic;
mod cli;
mod credential_recovery;
mod fleet;
mod readiness;
mod registry;
use backup_guests::archive::{BorgClient, Manifest};
use backup_guests::incus_api::query;
use backup_guests::incus_backend::IncusCli;
use backup_guests::journal::{Journal, JournalStore, Phase, SnapshotIntent};
use backup_guests::snapshot::{resume_if_needed, CaptureBatch, SnapshotBackend};
use backup_guests::staging::Stage;
use backup_guests::timed;
use operation_progress::{emit, Event};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const PROJECT: &str = "prod";

fn parse_repository_credential(value: &str) -> Result<String, String> {
    if !value.starts_with("ssh://")
        || !value.ends_with('\n')
        || value[..value.len() - 1]
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("invalid Borg repository credential".into());
    }
    Ok(value[..value.len() - 1].into())
}

fn borg_repository() -> Result<String, String> {
    if let Ok(path) = std::env::var("BORG_REPO_FILE") {
        if std::env::var_os("BORG_REPO").is_some() {
            return Err("set only one of BORG_REPO_FILE or BORG_REPO".into());
        }
        let value = fs::read_to_string(path)
            .map_err(|e| format!("read Borg repository credential: {e}"))?;
        return parse_repository_credential(&value);
    }
    std::env::var("BORG_REPO").map_err(|_| "BORG_REPO or BORG_REPO_FILE is required".into())
}

fn host_name() -> Result<String, String> {
    let mut value = [0u8; 256];
    if unsafe { libc::gethostname(value.as_mut_ptr().cast(), value.len()) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let value = value.split(|b| *b == 0).next().unwrap_or_default();
    let value = std::str::from_utf8(value).map_err(|e| e.to_string())?;
    let short = value.split('.').next().unwrap_or_default();
    if !name_is_safe(short) {
        return Err("unsafe host name".into());
    }
    Ok(short.into())
}

fn capacity_ok(total: u64, used: u64, minimum: u64) -> bool {
    total > 0 && used <= total && total - used >= minimum && total - used >= total / 10
}

fn check_capacity(
    instance: &PlannedInstance,
) -> Result<BTreeMap<String, serde_json::Value>, String> {
    let mut pools = BTreeMap::new();
    let minimum = std::env::var("INCUS_BACKUP_MIN_FREE_BYTES")
        .unwrap_or_else(|_| "268435456".into())
        .parse::<u64>()
        .map_err(|_| "invalid minimum free capacity")?;
    for pool in instance
        .volumes
        .iter()
        .map(|volume| &volume.pool)
        .collect::<BTreeSet<_>>()
    {
        let resources: serde_json::Value = query(&format!("/1.0/storage-pools/{pool}/resources"))?;
        let total = resources["space"]["total"]
            .as_u64()
            .ok_or("pool capacity unavailable")?;
        let used = resources["space"]["used"]
            .as_u64()
            .ok_or("pool usage unavailable")?;
        if !capacity_ok(total, used, minimum) {
            return Err(format!(
                "{pool}: insufficient space; need at least 10 percent and {minimum} free bytes"
            ));
        }
        pools.insert(
            pool.clone(),
            serde_json::json!({"used":used,"free":total-used,"reserve":minimum.max(total/10)}),
        );
    }
    Ok(pools)
}

#[derive(Debug, Deserialize)]
struct Instance {
    name: String,
    project: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    status: String,
    ephemeral: bool,
    expanded_devices: Option<BTreeMap<String, BTreeMap<String, String>>>,
    #[serde(default)]
    expanded_config: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct Volume {
    name: String,
    project: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    content_type: String,
    config: Option<BTreeMap<String, String>>,
    used_by: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct Pool {
    name: String,
    driver: String,
    config: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct PlannedVolume {
    device: String,
    mount: String,
    pool: String,
    source: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct ExcludedDevice {
    device: String,
    mount: String,
    reason: &'static str,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct PlannedInstance {
    name: String,
    kind: String,
    status: String,
    identity: BTreeMap<String, String>,
    volumes: Vec<PlannedVolume>,
    excluded_devices: Vec<ExcludedDevice>,
    violations: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Plan {
    schema_version: u32,
    project: &'static str,
    instances: Vec<PlannedInstance>,
    retained_instances: Vec<String>,
}

#[cfg(test)]
fn metadata<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let json: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let payload = json.get("metadata").unwrap_or(&json);
    serde_json::from_value(payload.clone()).map_err(|e| e.to_string())
}

fn name_is_safe(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn device_candidate(
    instance: &Instance,
    device_name: &str,
    path: &str,
    device: &BTreeMap<String, String>,
) -> Result<PlannedVolume, String> {
    let pool = device
        .get("pool")
        .ok_or_else(|| format!("{path}: missing pool"))?;
    if !matches!(pool.as_str(), "fast" | "bulk") {
        return Err(format!("{path}: pool must be fast or bulk, got {pool}"));
    }
    if device.get("type").map(String::as_str) != Some("disk") {
        return Err(format!("{path}: device must be a disk"));
    }
    let source = device
        .get("source")
        .ok_or_else(|| format!("{path}: missing custom volume source"))?;
    if !name_is_safe(source) {
        return Err(format!("{path}: unsafe volume source name"));
    }
    if device.get("dependent").map(String::as_str) == Some("true") {
        return Err(format!(
            "{path}: dependent volume would not survive instance deletion"
        ));
    }
    if device.get("io.cache").map(String::as_str) == Some("unsafe") {
        return Err(format!("{path}: unsafe filesystem caching is prohibited"));
    }
    if instance.kind == "virtual-machine"
        && device.get("io.bus").map(String::as_str) != Some("virtiofs")
    {
        return Err(format!("{path}: VM device must explicitly use VirtioFS"));
    }
    Ok(PlannedVolume {
        device: device_name.to_owned(),
        mount: path.to_owned(),
        pool: pool.clone(),
        source: source.clone(),
    })
}

fn plan_instance(instance: &Instance) -> PlannedInstance {
    let mut plan = PlannedInstance {
        name: instance.name.clone(),
        kind: instance.kind.clone(),
        status: instance.status.clone(),
        identity: instance
            .expanded_config
            .iter()
            .filter(|(k, _)| {
                matches!(
                    k.as_str(),
                    "volatile.uuid"
                        | "volatile.uuid.generation"
                        | "volatile.base_image"
                        | "user.service.revision"
                        | "user.service.kind"
                        | "user.service.backup-point"
                        | "user.service.data-backup"
                )
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        volumes: Vec::new(),
        excluded_devices: Vec::new(),
        violations: Vec::new(),
    };
    if instance.project.as_deref() != Some(PROJECT) {
        plan.violations
            .push("missing or non-production project classification".into());
    }
    if !name_is_safe(&instance.name) {
        plan.violations.push("unsafe instance name".into());
    }
    if instance.ephemeral {
        plan.violations
            .push("ephemeral production instance; never stop or back up".into());
    }
    if instance.kind != "container" && instance.kind != "virtual-machine" {
        plan.violations.push("unsupported instance type".into());
    }
    if instance.status != "Running" && instance.status != "Stopped" {
        plan.violations.push("unsupported instance status".into());
    }
    let Some(devices) = &instance.expanded_devices else {
        plan.violations.push("expanded devices unavailable".into());
        return plan;
    };
    let unbacked = match plan
        .identity
        .get("user.service.data-backup")
        .map(String::as_str)
    {
        None => false,
        Some("false") => true,
        _ => {
            plan.violations.push("invalid data policy".into());
            false
        }
    };
    let mut mounts = BTreeSet::new();
    for (name, device) in devices {
        if device.get("type").map(String::as_str) != Some("disk") {
            continue;
        }
        let path = device.get("path").map(String::as_str).unwrap_or("");
        let data_source = format!("{}-data", instance.name);
        let owned_data = path == "/data" && device.get("source") == Some(&data_source);
        if owned_data && name != "data" {
            plan.violations.push("unexpected data device name".into());
        }
        if path == "/persist" || path == "/persist-data" || owned_data {
            if !mounts.insert(path.to_owned()) {
                plan.violations.push(format!("duplicate mount at {path}"));
                continue;
            }
            match device_candidate(instance, name, path, device) {
                Ok(_) if owned_data && unbacked => plan.excluded_devices.push(ExcludedDevice {
                    device: name.clone(),
                    mount: path.into(),
                    reason: "unbacked service data",
                }),
                Ok(volume) => plan.volumes.push(volume),
                Err(error) => plan.violations.push(error),
            }
        } else {
            if path.starts_with("/persist/") || path.starts_with("/persist-data/") {
                plan.violations.push(format!(
                    "{path}: nested disk mount under persistence cannot be safely archived"
                ));
            }
            plan.excluded_devices.push(ExcludedDevice {
                device: name.clone(),
                mount: path.to_owned(),
                reason: "outside persistence allowlist",
            });
        }
    }
    if unbacked && !mounts.contains("/data") {
        plan.violations.push("missing unbacked data disk".into());
    }
    if mounts.contains("/data")
        && (mounts.contains("/persist-data")
            || plan.excluded_devices.iter().any(|d| {
                (d.mount == "/data" && !(unbacked && d.device == "data"))
                    || d.mount.starts_with("/data/")
            }))
    {
        plan.violations
            .push("duplicate or nested data mount".into());
    }
    if !mounts.contains("/persist") {
        plan.violations
            .push("required /persist mount missing".into());
    }
    if plan.volumes.len() == 2
        && plan.volumes[0].pool == plan.volumes[1].pool
        && plan.volumes[0].source == plan.volumes[1].source
    {
        plan.violations
            .push("primary and secondary mounts reference the same volume".into());
    }
    plan
}

fn reference_is_owner(reference: &str, instance: &str) -> bool {
    let (path, query) = reference.split_once('?').unwrap_or((reference, ""));
    path == format!("/1.0/instances/{instance}")
        && (query.is_empty() || query.split('&').any(|part| part == "project=prod"))
}

fn validate_volume_metadata(
    volume: &PlannedVolume,
    instance: &str,
    details: &Volume,
    pool: &Pool,
) -> Result<(), String> {
    if details.name != volume.source
        || details.project.as_deref() != Some(PROJECT)
        || details.kind != "custom"
        || details.content_type != "filesystem"
    {
        return Err(format!(
            "{}: not the expected custom filesystem volume",
            volume.mount
        ));
    }
    if pool.name != volume.pool || pool.driver != "zfs" {
        return Err(format!("{}: backing pool is not ZFS", volume.mount));
    }
    let volume_config = details
        .config
        .as_ref()
        .ok_or_else(|| format!("{}: volume config unavailable", volume.mount))?;
    let pool_config = pool
        .config
        .as_ref()
        .ok_or_else(|| format!("{}: pool config unavailable", volume.mount))?;
    let block_mode = volume_config
        .get("zfs.block_mode")
        .map(String::as_str)
        .or_else(|| pool_config.get("volume.zfs.block_mode").map(String::as_str));
    if matches!(block_mode, Some("true" | "yes" | "1")) {
        return Err(format!("{}: ZFS block mode is unsupported", volume.mount));
    }
    let owners = details
        .used_by
        .as_ref()
        .ok_or_else(|| format!("{}: volume ownership unavailable", volume.mount))?;
    if owners.len() != 1 || !reference_is_owner(&owners[0], instance) {
        return Err(format!(
            "{}: volume is not exclusively owned by this instance",
            volume.mount
        ));
    }
    Ok(())
}

fn retained_restore(instance: &Instance) -> Result<bool, String> {
    let config = &instance.expanded_config;
    if !config.contains_key("user.service.restore-retained") {
        return Ok(false);
    }
    // A retained root is recovery evidence, never a running service. A marker
    // alone cannot exempt an application from the production backup boundary.
    if instance.project.as_deref() != Some(PROJECT)
        || instance.ephemeral
        || instance.status != "Stopped"
        || config.get("boot.autostart").map(String::as_str) != Some("false")
        || !instance.expanded_devices.as_ref().is_some_and(|devices| {
            !devices.is_empty()
                && devices
                    .values()
                    .all(|d| matches!(d.get("type").map(String::as_str), Some("disk" | "none")))
        })
    {
        return Err(format!(
            "{}: retained restore artifact is not stopped and network-fenced",
            instance.name
        ));
    }
    Ok(true)
}
fn run_plan(only: Option<&str>) -> Result<Plan, String> {
    let instances: Vec<Instance> = query("/1.0/instances?recursion=1&project=prod")?;
    let mut retained_instances = Vec::new();
    let mut selected = Vec::new();
    let mut names = BTreeSet::new();
    for instance in &instances {
        if !names.insert(&instance.name) {
            return Err("duplicate production instance in discovery".into());
        }
        // Check every retained fence even during scoped discovery.
        if retained_restore(instance)? {
            retained_instances.push(instance.name.clone());
        } else if only.is_none_or(|name| instance.name == name) {
            selected.push(instance);
        }
    }
    // Each request owns its Unix connection. Share one pool lookup across
    // all volumes while preserving Incus discovery and violation order.
    let pools = BTreeMap::from([
        ("fast", std::sync::OnceLock::new()),
        ("bulk", std::sync::OnceLock::new()),
    ]);
    let plans = fleet::map(&selected, 4, |instance| {
        let mut plan = plan_instance(instance);
        if plan.violations.is_empty() {
            for volume in &plan.volumes {
                let result = (|| -> Result<(), String> {
                    let details: Volume = query(&format!(
                        "/1.0/storage-pools/{}/volumes/custom/{}?project=prod",
                        volume.pool, volume.source
                    ))?;
                    let pool = pools
                        .get(volume.pool.as_str())
                        .ok_or("unknown production pool")?
                        .get_or_init(|| {
                            query::<Pool>(&format!("/1.0/storage-pools/{}", volume.pool))
                        })
                        .as_ref()
                        .map_err(Clone::clone)?;
                    validate_volume_metadata(volume, &instance.name, &details, pool)
                })();
                if let Err(error) = result {
                    plan.violations.push(error);
                }
            }
        }
        plan
    });
    Ok(Plan {
        schema_version: 1,
        project: PROJECT,
        instances: plans,
        retained_instances,
    })
}

fn cleanup_archived(
    store: &JournalStore,
    borg: &BorgClient,
    journal: &Journal,
    host: &str,
    verified: Option<Manifest>,
) -> Result<(), String> {
    let manifest = match verified {
        Some(manifest) => manifest,
        None if journal.binding.is_some() => {
            // An interrupted publication may have lost its reuse receipt.
            // Authenticate the existing upload against B again, never recapture.
            let mut intent = journal.clone();
            intent.phase = Phase::Resumed;
            let stage = Stage::prepare(
                &intent,
                host,
                &Path::new("/run/incus-backup").join(&journal.instance),
            )?;
            let manifest = borg.committed_manifest(journal, host, Some(stage.path()))?;
            stage.close()?;
            manifest
        }
        None => borg.committed_manifest(journal, host, None)?,
    };
    let backend = IncusCli::production_local();
    let state = backend.instance(&journal.project, &journal.instance)?;
    if state.id != journal.instance_id || state.kind != journal.instance_kind || state.ephemeral {
        return Err("instance identity changed before snapshot cleanup".into());
    }
    Stage::cleanup_committed(
        &Path::new("/run/incus-backup").join(&journal.instance),
        journal,
        &manifest,
    )?;
    for volume in &journal.snapshots {
        if !backend.volume_attached(&journal.project, &journal.instance, volume)? {
            return Err("volume attachment changed before snapshot cleanup".into());
        }
        if backend.snapshot_exists(&journal.project, volume)? {
            let (dataset, guid) = backup_guests::staging::backing_snapshot(journal, volume)?;
            let expected = manifest
                .volumes
                .iter()
                .find(|entry| entry.source == volume.volume && entry.pool == volume.pool)
                .ok_or("snapshot absent from manifest")?;
            if dataset != expected.dataset || guid != expected.snapshot_guid {
                return Err("snapshot identity changed before cleanup".into());
            }
            if journal.binding.is_none() {
                backend.delete_snapshot(&journal.project, volume)?;
            }
        } else if journal.binding.is_some() {
            return Err("missing retained snapshot before publication".into());
        }
    }
    let mut cleaned = journal.clone();
    cleaned.phase = Phase::Cleaned;
    if journal.binding.is_some() {
        backup_guests::rolling::publish(&cleaned, &manifest).map_err(|e| e.to_string())?;
    }
    store.advance(&cleaned)?;
    // Removal approved the existing snapshot GUIDs. Keep them until the
    // locked worker has revalidated and deleted the owned volumes.
    if journal.binding.is_some() && !store.is_final_backup() {
        if let Err(e) = backup_guests::rolling::evict(&cleaned) {
            eprintln!("Previous snapshot cleanup deferred: {e}");
        }
    }
    Ok(())
}

fn archive_one(
    verified: &mut backup_guests::recovery::VerifiedImages,
    store: &JournalStore,
    borg: &BorgClient,
    journal: &Journal,
    host: &str,
) -> Result<(), String> {
    let root = Path::new("/run/incus-backup");
    let stage_path = root.join(&journal.instance);
    let stage = timed("staging persistence snapshots", || {
        Stage::prepare(journal, host, &stage_path)
    })?;
    let (archive, manifest) = borg.archive_in_run(store, journal, host, stage.path(), verified)?;
    stage.close()?;
    let mut archived = journal.clone();
    archived.phase = Phase::Archived;
    timed(
        if journal.binding.is_some() {
            "retaining verified local snapshot set"
        } else {
            "cleaning up verified persistence snapshots"
        },
        || cleanup_archived(store, borg, &archived, host, Some(manifest)),
    )?;
    emit(&journal.instance, Event::Capture(archive.clone()));
    println!("archived {archive}");
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureMode<'a> {
    Full,
    Manual,
    Scheduled(&'a str),
    Rotation,
    AfterRotation,
}

fn manual_candidate<'a>(
    enabled: bool,
    signed: bool,
    journals: &'a [Journal],
    instance: &PlannedInstance,
    identity: &backup_guests::journal::BackupIdentity,
) -> Option<&'a Journal> {
    if !enabled
        || !signed
        || journals.iter().any(|j| {
            j.instance == instance.name && !matches!(j.phase, Phase::Cleaned | Phase::Abandoned)
        })
    {
        return None;
    }
    latest_matching_point(journals, instance, identity)
}

fn prepare_runtime() -> Result<(), String> {
    let runtime = Path::new("/run/incus-backup");
    fs::create_dir_all(runtime).map_err(|error| format!("create runtime directory: {error}"))?;
    fs::set_permissions(runtime, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("protect runtime directory: {error}"))
}

fn run_backup_locked(
    store: &JournalStore,
    only: Option<&str>,
    approved: Option<&Plan>,
    mode: CaptureMode<'_>,
) -> Result<(), String> {
    let window = match mode {
        CaptureMode::Scheduled(w) => Some(w),
        _ => None,
    };
    store.require_no_lifecycle()?;
    let plan = selected_plan(only)?;
    if approved.is_some_and(|approved| *approved != plan) {
        return Err("backup discovery changed after approval; retry".into());
    }
    let host = host_name()?;
    let host = host.as_str();
    prepare_runtime()?;
    let (batch, pending) = CaptureBatch::open(store)?;
    let batch = std::sync::Mutex::new(batch);
    let run = |instances: &[PlannedInstance],
               only: Option<&str>,
               borg: BorgClient,
               binding: Option<&backup_guests::journal::BackupIdentity>|
     -> Result<(), String> {
        let backend = IncusCli::production_local();
        let mut failures = Vec::new();
        let mut verified = Default::default();
        let mut replayed = BTreeSet::new();
        let batch = &batch;
        let pending: Vec<_> = pending
            .iter()
            .filter(|journal| only.is_none_or(|name| journal.instance == name))
            .collect();
        if !pending.is_empty() {
            timed("checking Borg repository access", || borg.preflight())?;
        }
        let mut counts = BTreeMap::new();
        for journal in &pending {
            *counts.entry(journal.instance.clone()).or_insert(0) += 1;
        }
        for journal in pending {
            emit(&journal.instance, Event::Phase("Retrying snapshot".into()));
            eprintln!(
                "{}  retrying retained {} without a new capture",
                journal.instance, journal.recovery_point
            );
            replayed.insert(journal.instance.clone());
            let result = (|| -> Result<(), String> {
                if journal.binding.as_ref() != binding {
                    return Err("pending capture belongs to a different repository".into());
                }
                if counts[&journal.instance] != 1 {
                    return Err("multiple pending recovery points".into());
                }
                let instance = instances
                    .iter()
                    .find(|instance| instance.name == journal.instance)
                    .ok_or("pending service missing from plan")?;
                if !instance.violations.is_empty() {
                    return Err(instance.violations.join("; "));
                }
                if journal.phase == Phase::Archived {
                    return cleanup_archived(store, &borg, journal, host, None);
                }
                let guard = batch.lock().map_err(|_| "capture lock poisoned")?;
                let journal = match journal.phase {
                    Phase::Snapshotted => resume_if_needed(store, &backend, journal)?,
                    Phase::Resumed => journal.clone(),
                    _ => return Err("capture requires manual reconciliation".into()),
                };
                drop(guard);
                archive_one(&mut verified, store, &borg, &journal, host)
            })();
            if let Err(error) = result {
                failures.push(format!("{}: {error}", journal.instance));
            }
        }
        // The zero-capacity handoff bounds successful work to one upload and
        // one capture. A running guest is resumed before the producer can block.
        // Only the consumer owns Borg, stages mounts and cleans up snapshots.
        std::thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::sync_channel(0);
            let needs_preflight = replayed.is_empty();
            let first_image = instances
                .iter()
                .find(|p| p.violations.is_empty())
                .and_then(|p| p.identity.get("volatile.base_image"))
                .cloned();
            let capture = move || {
                let mut capture_errors = Vec::new();
                for instance in instances {
                    if replayed.contains(&instance.name) {
                        continue;
                    }
                    let result = (|| -> Result<Journal, String> {
                        if !instance.violations.is_empty() {
                            return Err(format!(
                                "violates the service contract: {}",
                                instance.violations.join("; ")
                            ));
                        }
                        readiness::before_stop(instance)?;
                        let mut batch = batch.lock().map_err(|_| "capture lock poisoned")?;
                        if std::env::var_os("BACKUP_CANCEL_FILE")
                            .is_some_and(|p| Path::new(&p).exists())
                        {
                            return Err("job cancelled before capture".into());
                        }
                        check_capacity(instance)?;
                        let state = backend.instance(PROJECT, &instance.name)?;
                        if instance.identity.get("volatile.uuid") != Some(&state.id)
                            || state.kind != instance.kind
                            || state.status != instance.status
                            || state.ephemeral
                        {
                            return Err(format!("{} changed since planning", instance.name));
                        }
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_err(|error| error.to_string())?
                            .as_nanos();
                        let point = format!("backup-guests-{now}-{}", std::process::id());
                        let intent = Journal {
                            binding: binding.cloned(),
                            window: window.map(str::to_owned),
                            schema_version: 1,
                            project: PROJECT.into(),
                            instance: instance.name.clone(),
                            instance_kind: state.kind,
                            instance_id: state.id,
                            original_status: state.status,
                            recovery_point: point.clone(),
                            snapshots: instance
                                .volumes
                                .iter()
                                .map(|volume| SnapshotIntent {
                                    pool: volume.pool.clone(),
                                    volume: volume.source.clone(),
                                    snapshot: point.clone(),
                                })
                                .collect(),
                            phase: Phase::Prepared,
                        };
                        timed(
                            &format!("capturing and resuming prod/{}", instance.name),
                            || batch.capture(&backend, &intent),
                        )
                    })();
                    match result {
                        Ok(captured) => {
                            if send
                                .send((captured, instance, std::time::Instant::now()))
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(error) => capture_errors.push(format!("{}: {error}", instance.name)),
                    }
                }
                capture_errors
            };
            let mut producer = None;
            if needs_preflight {
                let result = timed("checking Borg repository access and planned image", || {
                    borg.preflight_capture(first_image.as_deref(), &mut verified, || {
                        producer = Some(scope.spawn(capture));
                    })
                });
                if let Err(error) = result {
                    if producer.is_none() {
                        return Err(error);
                    }
                    // Access was confirmed. Retry the speculative image read
                    // against the staged manifest before attempting an upload.
                    eprintln!("image preverification failed, will recheck at upload: {error}");
                }
            } else {
                producer = Some(scope.spawn(capture));
            }
            for (captured, instance, start) in receive {
                let mut archive = || archive_one(&mut verified, store, &borg, &captured, host);
                let result = if binding.is_some()
                    && captured.original_status == "Running"
                    && matches!(
                        mode,
                        CaptureMode::Manual | CaptureMode::Scheduled(_) | CaptureMode::Full
                    ) {
                    readiness::during(instance, start, archive)
                } else {
                    archive()
                };
                if let Err(error) = result {
                    failures.push(format!("{}: {error}", captured.instance));
                }
            }
            failures.extend(
                producer
                    .expect("preflight started capture")
                    .join()
                    .expect("capture thread panicked"),
            );
            Ok::<(), String>(())
        })?;
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("\n"))
        }
    };
    let Some(settings) = registry::settings()? else {
        if window.is_some() {
            return Err("named windows require per-instance enrollment".into());
        }
        return run(
            &plan.instances,
            only,
            BorgClient::new(&borg_repository()?)?.reuse_ssh()?,
            None,
        );
    };
    let records = registry::all()?;
    let nominal = window
        .map(|w| registry::nominal(&settings.windows[w]))
        .transpose()?;
    let completed = if mode != CaptureMode::Full {
        store.pending()?
    } else {
        vec![]
    };
    let mut jobs = Vec::new();
    let mut failures = Vec::new();
    if only.is_none() {
        for b in records.iter().filter(|b| !b.retired() && !b.reserved()) {
            if !plan.instances.iter().any(|i| i.name == b.name) {
                failures.push(format!("{} missing from production discovery", b.name));
            }
        }
    }
    let decisions = fleet::map(
        &plan.instances,
        settings.workers,
        |instance| -> Result<_, String> {
            let b = &records[registry::active(&records, &instance.name)?];
            let policy = b.policy(instance)?;
            let identity = b.identity(instance)?;
            let already_captured = nominal.is_some_and(|due| {
                last_matching_capture(&completed, instance, &identity).is_some_and(|t| t >= due)
            });
            let due = (!already_captured
                && window.is_none_or(|w| policy.windows.iter().any(|v| v == w)))
                || pending.iter().any(|j| j.instance == instance.name);
            Ok(due.then_some((instance, b)))
        },
    );
    for (instance, decision) in plan.instances.iter().zip(decisions) {
        match decision {
            Ok(Some(job)) => jobs.push(job),
            Ok(None) => (),
            Err(e) => failures.push(format!("{}: {e}", instance.name)),
        }
    }
    for j in &pending {
        if only.is_none_or(|n| n == j.instance) && !jobs.iter().any(|(i, _)| i.name == j.instance) {
            failures.push(format!("{} has an unresolved pending capture", j.instance));
        }
    }
    for (i, _) in &jobs {
        emit(&i.name, Event::Queued);
    }
    let outcomes = fleet::map_ready(&jobs, settings.workers, |&(instance, b), retry| {
        let client = b.try_client(&settings, store.waits(), retry).transpose()?;
        emit(&instance.name, Event::Phase("Preflight".into()));
        let result = backup_guests::with_service(&instance.name, || -> Result<(), String> {
            let mut client = client?;
            let identity = b.identity(instance)?;
            if matches!(mode, CaptureMode::Rotation | CaptureMode::AfterRotation) {
                let baseline = if !settings.incremental_rotation
                    || !b.signed()
                    || pending.iter().any(|j| j.instance == instance.name)
                {
                    None
                } else if mode == CaptureMode::AfterRotation {
                    rotation_source(&completed, instance, &identity)
                } else {
                    latest_matching_point(&completed, instance, &identity)
                };
                if let Some(j) = baseline {
                    let archive = format!("{host}--prod--{}--{}", instance.name, j.recovery_point);
                    client = if mode == CaptureMode::AfterRotation {
                        client.incremental_after_rotation(archive)
                    } else {
                        client.incremental_from(archive)
                    };
                    eprintln!("Checking the rotation baseline for {}. Reused data relies on periodic full checks.", instance.name);
                } else {
                    eprintln!("Reading all volume data for rotation of {}.", instance.name);
                }
            } else if mode == CaptureMode::Manual {
                if let Some(j) = manual_candidate(
                    settings.incremental,
                    b.signed(),
                    &completed,
                    instance,
                    &identity,
                ) {
                    client = client
                        .incremental_from(format!(
                            "{host}--prod--{}--{}",
                            instance.name, j.recovery_point
                        ))
                        .reuse_verified_image();
                }
            } else if settings.incremental
                && window.is_some()
                && !pending.iter().any(|j| j.instance == instance.name)
            {
                client = client.incremental();
                if b.signed() {
                    client = client.reuse_verified_image();
                }
            }
            run(
                std::slice::from_ref(instance),
                Some(&instance.name),
                client.reuse_ssh()?,
                Some(&identity),
            )
        });
        emit(
            &instance.name,
            if result.is_ok() {
                Event::Completed
            } else {
                Event::Failed
            },
        );
        Some(result)
    });
    for ((instance, _), result) in jobs.iter().zip(outcomes) {
        if let Err(e) = result {
            failures.push(format!("{}: {e}", instance.name));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

// Yield only after all work in a maintenance batch finishes. Never carry an approval,
// writer, inventory, or pending-operation decision across the unlock.
fn next_batch(
    store: JournalStore,
    wait: bool,
    settings: &registry::Settings,
    records: &[registry::Binding],
    batch: &[PlannedInstance],
) -> Result<JournalStore, String> {
    drop(store);
    let guard = JournalStore::open_with_wait(Path::new("/var/lib/incus-backup/journals"), wait)?;
    guard.require_no_lifecycle()?;
    if registry::settings()?.as_ref() != Some(settings) || registry::all()? != records {
        return Err("backup registry changed. Retry maintenance".into());
    }
    for instance in batch {
        if selected_plan(Some(&instance.name))?.instances.as_slice()
            != std::slice::from_ref(instance)
        {
            return Err(format!(
                "deployment changed before checking {}. Retry maintenance",
                instance.name
            ));
        }
    }
    Ok(guard)
}

fn verify_backup(wait: bool, only: Option<&str>, compare: bool) -> Result<(), String> {
    let root = Path::new("/var/lib/incus-backup/journals");
    let configured = registry::settings()?;
    let store = if !compare && configured.is_some() {
        JournalStore::inspection(root, wait)?
    } else {
        JournalStore::open_with_wait(root, wait)?
    };
    store.require_no_lifecycle()?;
    if configured != registry::settings()? {
        return Err("backup settings changed. Retry verification".into());
    }
    if let Some(settings) = configured {
        let mut failures = Vec::new();
        let records = registry::all()?;
        let plan = selected_plan(only)?;
        let total = plan.instances.len();
        let progress = fleet::Progress::new(total);
        let journals = if compare {
            prepare_runtime()?;
            store.pending()?
        } else {
            vec![]
        };
        for i in &plan.instances {
            emit(&i.name, Event::Queued);
        }
        let results = fleet::map_ready(&plan.instances, settings.read_workers, |i, retry| {
            let ready = (|| -> Result<_, String> {
                let b = &records[registry::active(&records, &i.name)?];
                b.policy(i)?;
                Ok(b.try_client(&settings, wait, retry)?
                    .map(|client| (b, client)))
            })()
            .transpose()?;
            emit(&i.name, Event::Phase("Checking".into()));
            eprintln!("Checking {}", i.name);
            let result = backup_guests::with_service(&i.name, || {
                let (b, client) = ready?;
                if registry::settings()?.as_ref() != Some(&settings) || registry::all()? != records
                {
                    return Err("backup configuration changed. Retry verification".into());
                }
                if compare {
                    let j = latest_matching_point(&journals, i, &b.identity(i)?)
                        .ok_or("No completed capture for this deployment")?;
                    let record = backup_guests::rolling::read(&i.name, &j.recovery_point)
                        .map_err(|e| format!("No retained local snapshot set: {e}"))?;
                    if record.journal != *j || record.manifest.host != host_name()? {
                        return Err("local snapshot pairing changed".into());
                    }
                    record.check().map_err(|e| e.to_string())?;
                    let mut intent = j.clone();
                    intent.phase = Phase::Resumed;
                    let stage = Stage::prepare(
                        &intent,
                        &record.manifest.host,
                        &Path::new("/run/incus-backup").join(format!(".compare-{}", i.name)),
                    )?;
                    client.compare_snapshot(&record, stage.path())?;
                    return stage.close();
                }
                client.verify_with_progress(|bytes| progress.report(&i.name, bytes))?;
                if let Some(check) =
                    backup_guests::archive::RepositoryCheck::load(&b.identity(i)?.repository_id)
                {
                    println!(
                        "{}  Full repository check completed {}",
                        i.name,
                        backup_guests::lifecycle::restore::capture_time(check.time)
                    );
                }
                Ok(())
            });
            emit(
                &i.name,
                if result.is_ok() {
                    Event::Completed
                } else {
                    Event::Failed
                },
            );
            progress.finish(&i.name, result.is_ok());
            Some(result)
        });
        for (i, result) in plan.instances.iter().zip(results) {
            if let Err(e) = result {
                failures.push(format!("{}: {e}", i.name));
            }
        }
        for b in records.iter().filter(|b| !b.retired() && !b.reserved()) {
            if only.is_none() && !plan.instances.iter().any(|i| i.name == b.name) {
                failures.push(format!("{} missing from production discovery", b.name))
            }
        }
        if !failures.is_empty() {
            return Err(failures.join("\n"));
        }
        if plan.instances.is_empty() {
            return Err("no active repositories to verify".into());
        }
    } else {
        if compare {
            return Err("Snapshot comparison requires per-instance mode".into());
        }
        if only.is_some() {
            return Err("verify NAME requires per-instance repositories. Use verify for the shared repository".into());
        }
        eprintln!("Checking shared Borg repository");
        BorgClient::new(&borg_repository()?)?.verify_data()?;
    }
    if compare {
        println!("Local snapshot contents and metadata match the latest archive. Remote payloads were not read.");
    } else {
        println!("Borg repository data verified");
    }
    Ok(())
}

fn maintenance(scope: &cli::Scope) -> Result<(), String> {
    load_environment()?;
    let mut store =
        JournalStore::open_with_wait(Path::new("/var/lib/incus-backup/journals"), scope.wait)?;
    store.require_no_lifecycle()?;
    if let Some(settings) = registry::settings()? {
        let plan = selected_plan(scope.name.as_deref())?;
        let records = registry::all()?;
        let tasks = fleet::map(&plan.instances, settings.read_workers, |i| {
            let b = &records[registry::active(&records, &i.name)?];
            Ok::<_, String>((
                b,
                b.policy(i)?.retention,
                i.identity.get("user.service.backup-point").cloned(),
            ))
        })
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        // Interactive approval stays one service at a time. For unattended
        // prune, parallelize the expensive reads and serialize all mutations.
        let width = if scope.yes || scope.plan {
            settings.read_workers
        } else {
            1
        };
        let mut failures = Vec::new();
        let progress = fleet::Progress::new(tasks.len());
        for (index, batch) in tasks.chunks(width).enumerate() {
            if index > 0 {
                store = next_batch(
                    store,
                    scope.wait,
                    &settings,
                    &records,
                    &plan.instances[index * width..index * width + batch.len()],
                )?;
            }
            let client = |(b, retention, protected): &(
                &registry::Binding,
                backup_guests::policy::Retention,
                Option<String>,
            )| {
                b.client(&settings)?
                    .with_retention(retention.clone())
                    .protect(protected.clone())
                    .reuse_ssh()
            };
            if width == 1 {
                let task = &batch[0];
                println!("{}  {}", task.0.name, task.1.flags()?.join(" "));
                maintain_one(scope, &store, client(task)?, Some(&task.0.name), None)?;
                continue;
            }
            let host = host_name()?;
            let snapshots = maintenance_snapshots(&store)?;
            let previews = fleet::map(batch, width, |task| {
                client(task)?.prune(&host, Some(&task.0.name), true)
            });
            for ((b, retention, _), preview) in batch.iter().zip(&previews) {
                println!("{}  {}", b.name, retention.flags()?.join(" "));
                if let Ok(preview) = preview {
                    let local = snapshots
                        .iter()
                        .filter(|s| s.instance == b.name)
                        .cloned()
                        .collect::<Vec<_>>();
                    show_retention(&host, &local, preview, true)?;
                }
            }
            if scope.plan {
                for ((b, _, _), preview) in batch.iter().zip(previews) {
                    if let Err(e) = preview {
                        failures.push(format!("{}: {e}", b.name));
                    }
                }
                continue;
            }
            let jobs = batch.iter().zip(previews).collect::<Vec<_>>();
            let checks = fleet::map(&jobs, width, |(task, preview)| {
                let b = task.0;
                let result = (|| {
                    let preview = preview.as_ref().map_err(Clone::clone)?;
                    b.authorize_prune(&settings, &preview.removals())?;
                    client(task)?
                        .check_retention(preview.clone(), |bytes| progress.report(&b.name, bytes))
                })();
                progress.finish(&b.name, result.is_ok());
                result
            });
            for (task, checked) in batch.iter().zip(checks) {
                let name = &task.0.name;
                match checked {
                    Err(e) => failures.push(format!("{name}: {e}")),
                    Ok(proof) => {
                        let local = snapshots
                            .iter()
                            .filter(|s| s.instance == *name)
                            .cloned()
                            .collect();
                        maintain_one(
                            scope,
                            &store,
                            client(task)?,
                            Some(name),
                            Some((proof, local)),
                        )?
                    }
                }
            }
        }
        if !failures.is_empty() {
            return Err(failures.join("\n"));
        }
        return Ok(());
    }
    maintain_one(
        scope,
        &store,
        BorgClient::new(&borg_repository()?)?.reuse_ssh()?,
        scope.name.as_deref(),
        None,
    )
}
fn maintenance_snapshots(
    store: &JournalStore,
) -> Result<Vec<backup_guests::local::LocalSnapshot>, String> {
    let journals = store.pending()?;
    if journals
        .iter()
        .any(|p| !matches!(p.phase, Phase::Cleaned | Phase::Abandoned))
    {
        return Err("maintenance refused while recovery points are pending".into());
    }
    backup_guests::local::snapshots(PROJECT, Some(&journals))
}

fn show_retention(
    host: &str,
    snapshots: &[backup_guests::local::LocalSnapshot],
    preview: &backup_guests::archive::Retention,
    dedicated: bool,
) -> Result<(), String> {
    if dedicated {
        let removals = preview.removals();
        println!("Proposed archive removals   {}", removals.len());
        for id in removals {
            println!("  Remove archive  {id}");
        }
    }
    for report in &preview.reports {
        println!("{report}");
    }
    backup_guests::local::prune(host, snapshots, &preview.retained, true)
}

fn maintain_one(
    scope: &cli::Scope,
    store: &JournalStore,
    borg: BorgClient,
    only: Option<&str>,
    checked: Option<(
        backup_guests::archive::CheckedRetention,
        Vec<backup_guests::local::LocalSnapshot>,
    )>,
) -> Result<(), String> {
    let host = host_name()?;
    let (preview, snapshots, checked) = if let Some((proof, local)) = checked {
        (proof.plan().clone(), local, Some(proof))
    } else {
        let mut snapshots = maintenance_snapshots(store)?;
        snapshots.retain(|s| only.is_none_or(|name| s.instance == name));
        let preview = borg.prune(&host, only, true)?;
        show_retention(&host, &snapshots, &preview, registry::settings()?.is_some())?;
        (preview, snapshots, None)
    };
    if scope.plan {
        return Ok(());
    }
    confirm(
        "Apply this Borg retention and local snapshot cleanup",
        scope.yes,
    )?;
    if let (Some(name), Some(settings)) = (only, registry::settings()?) {
        let records = registry::all()?;
        let b = &records[registry::active(&records, name)?];
        let i = &selected_plan(Some(name))?.instances[0];
        b.authorize_prune(&settings, &preview.removals())?;
        if !borg.matches_policy(
            &b.identity(i)?,
            &b.policy(i)?.retention,
            i.identity.get("user.service.backup-point"),
        ) {
            return Err("deployment or retention changed after approval".into());
        }
    }
    let mut current = maintenance_snapshots(store)?;
    current.retain(|s| only.is_none_or(|name| s.instance == name));
    if snapshots != current || borg.prune(&host, only, true)? != preview {
        return Err("retention or snapshot inventory changed after approval; retry".into());
    }
    let id = format!(
        "lifecycle-prune-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos(),
        std::process::id()
    );
    let mut command = vec!["backup-guests".into(), "prune".into()];
    if let Some(name) = only {
        command.push(name.into());
    }
    store.begin_lifecycle(&id, &command)?;
    let result = (|| {
        let retained = if let Some(proof) = checked {
            borg.apply_checked(&host, only.ok_or("missing service")?, &preview, proof)?
        } else {
            borg.apply_retention(&host, only, &preview)?
        };
        for report in retained.reports {
            println!("{report}");
        }
        backup_guests::local::prune(&host, &snapshots, &retained.retained, false)
    })();
    if let Err(error) = result {
        return Err(format!("{error}\n{}", store.lifecycle_guidance(&id)));
    }
    store.resolve_lifecycle(&id)
}

fn confirm(prompt: &str, yes: bool) -> Result<(), String> {
    use std::io::{self, IsTerminal, Write};
    if yes {
        return Ok(());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("an interactive terminal or --yes is required; use --plan to inspect".into());
    }
    print!("{prompt}? [y/N] ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Err("operation declined; no changes made".into());
    }
    Ok(())
}

fn selected_plan(only: Option<&str>) -> Result<Plan, String> {
    let mut plan = run_plan(only)?;
    if let Some(name) = only {
        plan.retained_instances.retain(|instance| instance == name);
        if plan.instances.is_empty() {
            return Err("requested production service was not found".into());
        }
    }
    Ok(plan)
}

fn capture_store(root: &Path, wait: bool) -> Result<JournalStore, String> {
    if registry::settings()?.is_none() {
        return JournalStore::open_with_wait(root, wait);
    }
    let store = JournalStore::capture(root, wait)?;
    if registry::settings()?.is_none() {
        return Err("repository mode changed. Retry backup".into());
    }
    Ok(store)
}

fn run_command(scope: &cli::Scope) -> Result<(), String> {
    let root = Path::new("/var/lib/incus-backup/journals");
    let store = if !scope.plan || root.exists() {
        Some(capture_store(root, scope.wait)?)
    } else {
        None
    };
    if !scope.plan {
        store
            .as_ref()
            .ok_or("missing backup lock")?
            .require_no_lifecycle()?;
    }
    let only = scope.name.as_deref();
    let plan = selected_plan(only)?;
    // Inspection neither loads credentials nor initializes a recovery journal.
    let mut preview = serde_json::to_value(&plan).map_err(|e| e.to_string())?;
    let mut capacity = BTreeMap::new();
    for pool in plan
        .instances
        .iter()
        .flat_map(|i| &i.volumes)
        .map(|v| &v.pool)
        .collect::<BTreeSet<_>>()
    {
        capacity.insert(
            pool,
            query::<serde_json::Value>(&format!("/1.0/storage-pools/{pool}/resources"))?,
        );
    }
    preview["pool_resources"] = serde_json::to_value(capacity).map_err(|e| e.to_string())?;
    let pending = if let Some(store) = &store {
        store.pending()?
    } else {
        vec![]
    };
    preview["pending_captures"] = serde_json::to_value(
        pending
            .iter()
            .filter(|p| only.is_none_or(|n| p.instance == n))
            .filter(|p| !matches!(p.phase, Phase::Cleaned | Phase::Abandoned))
            .collect::<Vec<_>>(),
    )
    .map_err(|e| e.to_string())?;
    if let Some(store) = &store {
        let marker = root.join(".lifecycle");
        if marker.exists() {
            preview["blocked_lifecycle"] =
                serde_json::from_slice(&fs::read(marker).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
        }
        if !scope.plan {
            store.require_no_lifecycle()?;
        }
    }
    let mut invalid_binding = false;
    if let Some(settings) = registry::settings()? {
        let all = registry::all()?;
        let bindings = fleet::map(
            &plan.instances,
            settings.read_workers,
            |i| -> Result<_, String> {
                let b = &all[registry::active(&all, &i.name)?];
                Ok((b.path(), b.policy(i)?, b.identity(i)?, b.signed()))
            },
        );
        for (index, (i, binding)) in plan.instances.iter().zip(bindings).enumerate() {
            match binding {
                Ok((path, policy, identity, signed)) => {
                    let check = if manual_candidate(
                        scope.incremental && settings.incremental,
                        signed,
                        &pending,
                        i,
                        &identity,
                    )
                    .is_some()
                    {
                        "incremental candidate (full readback if baseline unavailable)"
                    } else {
                        "full verification"
                    };
                    preview["instances"][index]["backup"] = serde_json::json!({"identity":identity,"path":path,"policy":policy,"verification":check});
                    if !scope.plan {
                        println!("{} → {}  {check}", i.name, path);
                    }
                }
                Err(error) if scope.plan => {
                    invalid_binding = true;
                    preview["instances"][index]["backup"] = serde_json::json!({"blocked":error});
                }
                Err(error) => return Err(error),
            }
        }
    }
    if scope.plan {
        println!(
            "{}",
            serde_json::to_string_pretty(&preview).map_err(|e| e.to_string())?
        );
        return if invalid_binding || plan.instances.iter().any(|i| !i.violations.is_empty()) {
            Err("backup plan contains contract violations".into())
        } else {
            Ok(())
        };
    }
    println!(
        "{:<22} {:<16} {:<10} PERSISTENT VOLUMES",
        "PRODUCTION SERVICE", "TYPE", "STATE"
    );
    for instance in &plan.instances {
        println!(
            "{:<22} {:<16} {:<10} {}",
            instance.name,
            instance.kind,
            instance.status,
            instance
                .volumes
                .iter()
                .map(|v| format!("{}/{}", v.pool, v.source))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for violation in &instance.violations {
            eprintln!("  Blocked: {violation}");
        }
        if instance.violations.is_empty() {
            check_capacity(instance)?;
        }
    }
    for record in pending.iter().filter(|p| {
        only.is_none_or(|n| p.instance == n)
            && !matches!(p.phase, Phase::Cleaned | Phase::Abandoned)
    }) {
        println!(
            "Resume {}  {}  {:?}",
            record.instance, record.recovery_point, record.phase
        );
    }
    confirm(
        "Back up these production services (running guests are briefly stopped)",
        scope.yes,
    )?;
    load_environment()?;
    run_backup_locked(
        store.as_ref().ok_or("missing backup lock")?,
        only,
        Some(&plan),
        if scope.incremental {
            CaptureMode::Manual
        } else {
            CaptureMode::Full
        },
    )
}

fn history(scope: &cli::Scope) -> Result<(), String> {
    load_environment()?;
    let mut points = Vec::new();
    let mut failures = Vec::new();
    if let Some(settings) = registry::settings()? {
        let _guard = JournalStore::inspection(Path::new("/var/lib/incus-backup/journals"), false)?;
        let bindings = registry::selected(scope.name.as_deref())?;
        let results = fleet::map(&bindings, settings.read_workers, |b| {
            b.available_client(&settings)?
                .history(Some(&b.name), scope.verify)
        });
        for (b, result) in bindings.iter().zip(results) {
            if b.retired() && !scope.json {
                eprintln!("{} retired or awaiting restore. Use backup-admin recover-host --plan for independently accessible history.", b.path());
            }
            match result {
                Ok(entries) => points.extend(entries),
                Err(e) => failures.push(format!("{}: {e}", b.name)),
            }
        }
    } else {
        points =
            BorgClient::new(&borg_repository()?)?.history(scope.name.as_deref(), scope.verify)?;
    }
    if points.is_empty() && !failures.is_empty() {
        return Err(failures.join("\n"));
    }
    if scope.name.is_some() && points.is_empty() {
        return Err("requested production service has no Borg history".into());
    }
    use backup_guests::lifecycle::restore::capture_time;
    let mut seen = BTreeSet::new();
    points.sort_by_key(|(p, _)| {
        std::cmp::Reverse(p.manifest.recovery_metadata.capture_timestamp_unix)
    });
    if scope.latest {
        points.retain(|(p, _)| {
            seen.insert((
                p.manifest.host.clone(),
                p.manifest.instance.clone(),
                p.manifest.binding.as_ref().map(|b| b.service_id.clone()),
            ))
        });
    }
    let hosts = points
        .iter()
        .map(|(p, _)| p.manifest.host.clone())
        .collect::<BTreeSet<_>>();
    let mut ids: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for (p, _) in &points {
        if let Some(b) = &p.manifest.binding {
            ids.entry(p.manifest.instance.clone())
                .or_default()
                .insert(b.service_id.clone());
        }
    }
    let label = |m: &Manifest| {
        if let Some(b) = &m.binding {
            if ids[&m.instance].len() > 1 {
                return format!("{}-{}", m.instance, &b.service_id[..12]);
            }
        }
        if hosts.len() == 1 {
            m.instance.clone()
        } else {
            format!("{}/{}", m.host, m.instance)
        }
    };
    let width = points
        .iter()
        .map(|(p, _)| label(&p.manifest).len())
        .max()
        .unwrap_or_default()
        .max(12);
    let saved = if scope.json {
        Vec::new()
    } else {
        operation_progress::saved()
    };
    let jobs = registry::JobIndex::new(&saved);
    if !scope.json {
        if points.is_empty() {
            println!("No production recovery points found.");
            return Ok(());
        }
        if hosts.len() == 1 {
            println!("Production recovery points on {}", hosts.first().unwrap());
        }
        println!(
            "{:<19}  {:<width$}  TYPE  VERSION     {:>7}  {:>9}  {:>9}  {:>6}  CHECK",
            "CAPTURED (HOST)",
            if hosts.len() == 1 {
                "SERVICE"
            } else {
                "HOST/SERVICE"
            },
            "ELAPSED",
            "SENT",
            "RECEIVED",
            "REUSE"
        );
    }
    for (point, checked) in &points {
        let m = &point.manifest;
        let meta = &m.recovery_metadata;
        let revision = meta.configuration_revision.as_deref().unwrap_or("-");
        if !scope.json {
            use operation_progress::{local_time, size};
            let job = jobs.captures.get(point.archive.as_str()).copied();
            let metric = |f: fn(&operation_progress::Row) -> String| {
                job.map_or_else(|| "—".into(), |j| f(j.row))
            };
            let version = backup_guests::archive::release_label(
                backup_guests::archive::archived_version(&meta.image_properties),
            );
            let status = match checked {
                Err(_) if !point.image_retained => "FAILED (image missing)",
                Err(_) => "FAILED",
                Ok(()) if scope.verify => "data",
                Ok(()) => "metadata",
            };
            let local = if m.binding.is_some()
                && backup_guests::rolling::read(&m.instance, &m.recovery_point)
                    .is_ok_and(|r| r.manifest == *m && r.check().is_ok())
            {
                " + local ZFS"
            } else {
                ""
            };
            println!(
                "{:<19}  {:<width$}  {:<4}  {:<10}  {:>7}  {:>9}  {:>9}  {:>6}  {status}{local}",
                local_time(meta.capture_timestamp_unix),
                label(m),
                if m.instance_type == "container" {
                    "CT"
                } else {
                    "VM"
                },
                version,
                job.map_or_else(|| "—".into(), |j| j.elapsed()),
                metric(|row| size(row.uploaded)),
                metric(|row| size(row.downloaded)),
                metric(operation_progress::Row::reuse)
            );
            if scope.details {
                println!("  Captured  {}", capture_time(meta.capture_timestamp_unix));
                if let Some(job) = job {
                    println!(
                        "  Job       {}   {}   Root image receipt reused   {}",
                        job.summary.id,
                        job.summary.command,
                        if job.row.image_cached { "yes" } else { "no" }
                    );
                }
                if let Some(rates) = job.and_then(|j| j.row.average_rates()) {
                    println!("  {rates}");
                }
                if let Some(b) = &m.binding {
                    println!(
                        "  Service ID  {}\n  Repository  {}",
                        b.service_id, b.repository_id
                    );
                }
                println!(
                    "  Archive   {}\n  Revision  {}\n  Image     {}",
                    point.archive, revision, meta.root_image
                );
            }
        }
        if let Err(error) = checked {
            failures.push(format!("{}: {error}", point.archive));
        }
    }
    if !scope.json {
        println!(
            "REUSE is the share of volume bytes verified from a prior check. — means unavailable."
        );
        println!(
            "{} shown, {} errors. {}",
            points.len(),
            failures.len(),
            if scope.verify {
                "Successful rows have data verified."
            } else {
                "Metadata checked, data not verified by this listing. Use history --verify to read back the selected data and images."
            }
        );
    }
    if scope.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&points.iter().map(|(p, _)| p).collect::<Vec<_>>())
                .map_err(|e| e.to_string())?
        );
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

fn remove_history(service: &str, yes: bool) -> Result<(), String> {
    use std::io::{self, Write};
    if unsafe { libc::geteuid() } != 0 {
        return Err("backup removal requires root on the host".into());
    }
    let project = PROJECT;
    if !name_is_safe(service) {
        return Err("usage: backup-guests remove NAME [--yes-data-loss]".into());
    }
    load_environment()?;
    let borg = if let Some(settings) = registry::settings()? {
        let records = registry::selected(Some(service))?;
        if records.len() != 1 || !records[0].retired() {
            return Err("removal requires one unambiguous retired repository".into());
        }
        if records[0].signed() {
            return Err(
                "signed retired history is protected. Preserve it for independent recovery".into(),
            );
        }
        records[0].client(&settings)?.reuse_ssh()?
    } else {
        BorgClient::new(&borg_repository()?)?.reuse_ssh()?
    };
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    store.require_no_lifecycle()?;
    if store
        .pending()?
        .iter()
        .any(|p| !matches!(p.phase, Phase::Cleaned | Phase::Abandoned))
    {
        return Err("backup removal refused while recovery points are pending".into());
    }
    let plan = borg.plan_removal(&host_name()?, project, service)?;
    println!(
        "Remove Borg history for {}/{}/{}",
        plan.host, project, service
    );
    println!("Repository ID: {}", plan.repository_id);
    println!("{} recovery archives:", plan.points.len());
    for archive in plan.points.keys() {
        println!("  {archive}");
    }
    println!(
        "{} image archives with no remaining managed references:",
        plan.images.len()
    );
    for image in &plan.images {
        println!("  {image}");
    }
    println!("Archives disappear from the catalog immediately. Later compaction reclaims their storage.\nShared images, other service histories and guest data remain. A live service will be backed up again; local snapshot caches are reconciled by prune.");
    if !yes {
        if unsafe { libc::isatty(0) != 1 || libc::isatty(1) != 1 } {
            return Err(
                "backup removal requires an interactive terminal or --yes-data-loss".into(),
            );
        }
        print!("Delete this backup history? [y/N] ");
        io::stdout().flush().map_err(|e| e.to_string())?;
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err("operation declined; backup history unchanged".into());
        }
    }
    let id = format!(
        "lifecycle-remove-backups-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos(),
        std::process::id()
    );
    store.inherit_lock()?;
    store.begin_lifecycle_with_details(
        &id,
        &["backup-guests".into(), "remove".into(), service.into()],
        serde_json::to_value(&plan).map_err(|e| e.to_string())?,
    )?;
    if let Err(error) = borg.remove_archives(&plan) {
        return Err(format!("{error}\n{}", store.lifecycle_guidance(&id)));
    }
    store.resolve_lifecycle(&id)?;
    println!(
        "Removed {} recovery archives and {} unreferenced images; compaction remains separate.",
        plan.points.len(),
        plan.images.len()
    );
    Ok(())
}

fn abandon(project: &str, name: &str, point: &str) -> Result<(), String> {
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    let journals = store.pending()?;
    let matches: Vec<_> = journals
        .iter()
        .filter(|journal| {
            journal.project == project
                && journal.instance == name
                && journal.recovery_point == point
                && matches!(
                    journal.phase,
                    Phase::Prepared | Phase::Quiescing | Phase::Abandoning
                )
        })
        .collect();
    if matches.len() != 1 {
        return Err("recovery point must identify exactly one partial capture".into());
    }
    backup_guests::snapshot::abandon_capture(&store, &IncusCli::production_local(), matches[0])?;
    println!("abandoned {point}; partial snapshots preserved for operator inspection");
    Ok(())
}

fn backup_time(record: &Journal) -> Option<u128> {
    record
        .recovery_point
        .strip_prefix("backup-guests-")?
        .split('-')
        .next()?
        .parse()
        .ok()
}

fn last_matching_capture(
    journals: &[Journal],
    instance: &PlannedInstance,
    identity: &backup_guests::journal::BackupIdentity,
) -> Option<u128> {
    latest_matching_point(journals, instance, identity).and_then(backup_time)
}

fn latest_matching_point<'a>(
    journals: &'a [Journal],
    instance: &PlannedInstance,
    identity: &backup_guests::journal::BackupIdentity,
) -> Option<&'a Journal> {
    let uuid = instance.identity.get("volatile.uuid")?;
    journals
        .iter()
        .filter(|j| {
            j.binding.as_ref() == Some(identity)
                && j.instance_kind == instance.kind
                && matches_capture(j, &instance.name, uuid, &instance.volumes)
        })
        .filter(|j| backup_time(j).is_some())
        .max_by_key(|j| backup_time(j))
}

// The root changed. Only its explicit, freshly protected predecessor may
// provide a chunk baseline, never proof of coverage of the new root.
fn paired_source<'a>(
    journals: &'a [Journal],
    instance: &PlannedInstance,
    identity: &backup_guests::journal::BackupIdentity,
) -> Option<&'a Journal> {
    let uuid = instance.identity.get("volatile.uuid")?;
    let point = instance.identity.get("user.service.backup-point")?;
    journals.iter().find(|j| {
        j.recovery_point == *point
            && j.instance_kind == instance.kind
            && j.binding.as_ref().is_some_and(|prior| {
                prior.service_id == identity.service_id
                    && prior.repository_id == identity.repository_id
            })
            && j.project == PROJECT
            && j.instance == instance.name
            && j.instance_id == *uuid
            && j.phase == Phase::Cleaned
            && j.snapshots.len() == instance.volumes.len()
            && instance.volumes.iter().all(|v| {
                j.snapshots
                    .iter()
                    .any(|s| s.volume == v.source && matches!(s.pool.as_str(), "fast" | "bulk"))
            })
    })
}

// Recovery can refer to an old pool. Incremental verification still
// requires the same physical layout, just like a fresh rotation receipt.
fn rotation_source<'a>(
    journals: &'a [Journal],
    instance: &PlannedInstance,
    identity: &backup_guests::journal::BackupIdentity,
) -> Option<&'a Journal> {
    let uuid = instance.identity.get("volatile.uuid")?;
    paired_source(journals, instance, identity)
        .filter(|j| matches_capture(j, &instance.name, uuid, &instance.volumes))
}

fn fresh_backup(
    record: &Journal,
    name: &str,
    instance_id: &str,
    volumes: &[PlannedVolume],
    since: u128,
) -> bool {
    record.window.is_none()
        && backup_time(record).is_some_and(|time| time >= since)
        && matches_capture(record, name, instance_id, volumes)
}

fn matches_capture(
    record: &Journal,
    name: &str,
    instance_id: &str,
    volumes: &[PlannedVolume],
) -> bool {
    record.project == PROJECT
        && record.instance == name
        && record.instance_id == instance_id
        && record.phase == Phase::Cleaned
        && record.snapshots.len() == volumes.len()
        && volumes.iter().all(|volume| {
            record
                .snapshots
                .iter()
                .any(|s| s.pool == volume.pool && s.volume == volume.source)
        })
}

// Operator backup commands default to the host append-only identity. Recovery
// export and full-access compaction keep their separate credential boundaries.
fn load_environment() -> Result<(), String> {
    if registry::settings()?.is_some() {
        if std::env::vars_os()
            .any(|(k, _)| k.as_encoded_bytes().starts_with(b"BORG_") && k != "BORG_HOST_ID")
        {
            return Err(
                "per-instance operations require a clean Borg credential environment".into(),
            );
        }
        return Ok(());
    }
    if std::env::var_os("BORG_REPO").is_none() && std::env::var_os("BORG_REPO_FILE").is_none() {
        let environment: BTreeMap<String, Option<String>> = serde_json::from_slice(
            &fs::read("/etc/backup-guests-environment.json").map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        for (key, value) in environment {
            if !matches!(
                key.as_str(),
                "BORG_REPO"
                    | "BORG_REPO_FILE"
                    | "BORG_PASSCOMMAND"
                    | "BORG_RSH"
                    | "BORG_BASE_DIR"
                    | "BORG_SECURITY_DIR"
            ) {
                return Err("invalid configured backup environment".into());
            }
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                std::env::set_var(key, value);
            }
        }
        let hostname = host_name()?;
        let machine = fs::read_to_string("/etc/machine-id").map_err(|e| e.to_string())?;
        std::env::set_var(
            "BORG_HOST_ID",
            format!("{}@{}", hostname.trim(), machine.trim()),
        );
    }
    Ok(())
}

fn configured_repository(name: &str) -> Result<(), String> {
    load_environment()?;
    if let Some(settings) = registry::settings()? {
        let records = registry::all()?;
        let b = &records[registry::active(&records, name)?];
        b.policy(&selected_plan(Some(name))?.instances[0])?;
        return b.available_client(&settings)?.preflight();
    }
    BorgClient::new(&borg_repository()?)?.preflight()
}

const HELP: &str = "backup-guests manages recovery points and restores services.

  status [NAME] [--details | --json]
  health [NAME] [--json]
  doctor [NAME] [--json]
  migration baseline [NAME]
  migration status [NAME] [--json]
  migration check MAX_GAP_SECONDS [NAME]
  onboard NAME [--plan]
  cancel NAME [--plan]
  maintenance audit|revoked|compact [SERVICE_ID]
  rotate-writer NAME [--plan]
  recover-host NAME SERVICE_ID REPOSITORY_ID
  restore prod NAME --latest [--plan]
  restore prod NAME ARCHIVE --service-id SERVICE_ID [--plan]
  enroll NAME [ACCOUNT@HOST REPOSITORY_ID]
  run [NAME] [--plan | --yes [--wait]]
  history [NAME] [--latest | --verify] [--details | --json]
  restore PROJECT [NAME [POINT]] [--list | --plan] [--yes-data-loss]
  prune [NAME] [--plan | --yes [--wait]]
  remove NAME [--yes-data-loss]
  verify [NAME] [--compare] [--wait]
  compact
  recovery-export [NAME]
  abandon-capture NAME POINT
  resolve-lifecycle ID
  with-lock [--wait] [--require-backup NAME UNIX_NANOSECONDS | --backup-stopped NAME] -- COMMAND [ARGS...]

Only restore takes PROJECT. Use prod for ZFS or Borg, test for local ZFS only.
Remove deletes backup history. Use deploy-guest remove to retire a live service.";

fn main() {
    let mut args: Vec<_> = std::env::args().collect();
    if args[1..] == ["--help"] {
        println!("{HELP}");
        return;
    }
    if args.get(1).is_some_and(|s| s == "deployment-status") && args.len() <= 3 {
        if let Err(e) = registry::status(
            args.get(2).map(String::as_str),
            true,
            false,
            "deployment-status",
        ) {
            eprintln!("backup: {e}");
            std::process::exit(4)
        }
        return;
    }
    if let Some(action @ ("onboard" | "cancel")) = args.get(1).map(String::as_str) {
        if args[2..] == ["--help"] {
            println!("backup-guests {action} NAME [--plan]\nOnboard enrolls an existing service and confirms its first recovery pair. Cancel only releases unused local reservations before writer creation.");
            return;
        }
        let preview = args.len() == 4 && args[3] == "--plan";
        let result = if args.len() != 3 && !preview {
            Err(format!("expected {action} NAME [--plan]"))
        } else if action == "cancel" {
            registry::cancel(&args[2], preview)
        } else {
            registry::onboard(&args[2], preview)
        };
        if let Err(e) = result {
            eprintln!("backup: {e}");
            std::process::exit(1)
        }
        return;
    }
    if args.get(1).is_some_and(|x| x == "rotate-writer") {
        let result = match &args[2..] {
            [name] if name_is_safe(name) => registry::rotate_writer(name, false),
            [name, flag] if name_is_safe(name) && flag == "--plan" => {
                registry::rotate_writer(name, true)
            }
            _ => Err("usage: backup-guests rotate-writer NAME [--plan]".into()),
        };
        if let Err(error) = result {
            eprintln!("backup: {error}");
            std::process::exit(1)
        }
        return;
    }
    if args[1..] == ["maintenance", "--help"] {
        println!("backup-guests maintenance audit|revoked|compact [SERVICE_ID]\n\nOmit the ID to choose a service by number. Start the matching backup-admin command on the workstation.\nThe fleet lifecycle lock stays held until signed release. Interruption requires manual reconciliation.\n  audit    Review an active service\n  compact  Exclude host writes during supervised workstation reclaim\n  revoked  Confirm both SSH ports deny the retired writer");
        return;
    }
    if args[1..] == ["enroll", "--help"] {
        println!("backup-guests enroll NAME\n\nUse a private terminal. Prepare a Hetzner Storage Box login rooted at /home, an independently verified host fingerprint and a 1Password recovery item. The wizard prints a repository-specific append-only authorized_keys line for port 23. Install it from a separate workstation before continuing.\nIn signed mode, run backup-admin enroll on your workstation and select this session. For a custom profile use backup-admin enroll PROFILE.json NAME. Manual completion of an independently verified empty repository with enroll NAME ACCOUNT@HOST REPOSITORY_ID is available only in the manual pilot.");
        return;
    }
    if matches!(
        args.get(1).map(String::as_str),
        Some(
            "enroll"
                | "dispatch"
                | "rotation-capture"
                | "post-rotation-capture"
                | "reserve"
                | "recover-host"
                | "maintenance"
        )
    ) {
        let result = load_environment().and_then(|()| {
            if args[1] == "maintenance" {
                return registry::independent_maintenance(&args[2..]);
            }
            if args[1] == "recover-host" {
                return registry::recover(&args[2..]);
            }
            if args[1] == "enroll" {
                return registry::enroll(&args[2..], None).map(|_| ());
            }
            if args[1] == "reserve" {
                if args.len() != 4 {
                    return Err("expected reserve NAME IMAGE".into());
                }
                return match registry::enroll(&args[2..3], Some(&args[3]))? {
                    registry::EnrollmentOutcome::Complete => Ok(()),
                    registry::EnrollmentOutcome::Reserved => std::process::exit(3),
                };
            }
            if matches!(
                args[1].as_str(),
                "rotation-capture" | "post-rotation-capture"
            ) {
                if args.len() != 3 || !name_is_safe(&args[2]) || registry::settings()?.is_none() {
                    return Err("expected rotation-capture NAME with per-instance settings".into());
                }
                let store = JournalStore::open_with_wait(
                    Path::new("/var/lib/incus-backup/journals"),
                    true,
                )?;
                let service = &args[2];
                if args[1] == "rotation-capture" {
                    return operation_progress::record_job(
                        &format!("pre-upgrade {service}"),
                        || run_backup_locked(&store, Some(service), None, CaptureMode::Rotation),
                    );
                }
                return operation_progress::record_job(&format!("post-upgrade {service}"), || {
                    let receipt = automatic::verified_upgrade(&store, service)?;
                    let id = format!(
                        "lifecycle-cleanup-{}",
                        backup_guests::lifecycle::stamp().map_err(|e| e.to_string())?
                    );
                    store.begin_lifecycle(&id, &args)?;
                    backup_guests::lifecycle::trial::cleanup(service, &receipt["identity"])
                        .map_err(|e| format!("{e}\n{}", store.lifecycle_guidance(&id)))?;
                    store.resolve_lifecycle(&id)
                });
            }
            if args.len() != 3 || !backup_guests::policy::WINDOWS.contains(&args[2].as_str()) {
                return Err("expected dispatch night|morning|afternoon|evening".into());
            }
            automatic::dispatch(&args[2])
        });
        if let Err(error) = result {
            eprintln!("backup: {error}");
            std::process::exit(1)
        }
        return;
    }
    if args.get(1).is_some_and(|s| s == "migration")
        && args
            .get(2)
            .is_some_and(|s| matches!(s.as_str(), "baseline" | "check"))
    {
        if let Err(e) = registry::migration(&args[2..]) {
            eprintln!("backup: {e}");
            std::process::exit(1)
        }
        return;
    }
    if let Some(mode @ ("status" | "health" | "doctor" | "migration")) =
        args.get(1).map(String::as_str)
    {
        if args.last().is_some_and(|a| a == "--help") {
            println!("backup-guests status|health|doctor [NAME] [--details | --json]\nbackup-guests migration baseline [NAME]  (shared writer)\nbackup-guests migration status [NAME] [--details | --json]\nbackup-guests migration check MAX_GAP_SECONDS [NAME]  (signed writer, requires follow-up point)\n--details also checks enroll-service status inside running guests.\nStatus shows local evidence. Health exits nonzero on unhealthy coverage. Doctor checks remote catalog IDs and image presence. Migration status additionally requires signed enrollment. No payload readback.");
            return;
        }
        let tail = if mode == "migration" {
            args[2..].strip_prefix(&[String::from("status")])
        } else {
            Some(&args[2..])
        };
        let result = tail
            .ok_or_else(|| "expected migration status".to_string())
            .and_then(|a| cli::scope("status", a))
            .and_then(|s| registry::status(s.name.as_deref(), s.json, s.details, mode));
        if let Err(e) = result {
            eprintln!("backup: {e}");
            std::process::exit(1)
        }
        return;
    }
    if args[1..] == ["run", "--help"] || args[1..] == ["prune", "--help"] {
        println!("backup-guests {} [NAME] [--plan | --yes [--wait]]\n\nScope is production only. Omit NAME to select all services.\n  --plan  Preview without changing backups\n  --yes   Skip interactive approval\n  --wait  Wait for the lifecycle lock (requires --yes)",args[1]);
        return;
    }
    if args[1..] == ["history", "--help"] {
        println!("backup-guests history [NAME] [--latest | --verify] [--details | --json]\n\nShow production captures newest first in host local time. Details include UTC. CT means container, VM means virtual machine.\nIndependent repositories are read concurrently.\n  --latest   Show the newest point per host and service\n  --details  Include UTC, full archive names, revisions and image fingerprints\n  --verify   Read and verify all selected data and images (can take hours)\n  --json     Emit recovery points for scripts. Check the exit status for failures.");
        return;
    }
    if args[1..] == ["restore", "--help"] {
        println!("{}", backup_guests::lifecycle::restore::HELP);
        return;
    }
    // Restore uses operator-provided recovery credentials only. Dispatch
    // before loading the unattended backup environment.
    if matches!(
        args.get(1).map(String::as_str),
        Some("restore" | "--restore-worker" | "--local-restore-worker")
    ) {
        if let Err(error) = registry::restore(&args[1..]) {
            eprintln!("backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).is_some_and(|s| s == "remove") {
        let result = if args.len() == 3 || (args.len() == 4 && args[3] == "--yes-data-loss") {
            remove_history(&args[2], args.len() == 4)
        } else {
            Err("usage: backup-guests remove NAME [--yes-data-loss]".into())
        };
        if let Err(error) = result {
            eprintln!("backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 3 && args[1] == "recovery-export" {
        if let Err(e) = load_environment().and_then(|()| registry::export(&args[2])) {
            eprintln!("backup: {e}");
            std::process::exit(1)
        }
        return;
    }
    if args.len() == 2 && args[1] == "recovery-export" {
        if let Err(error) = credential_recovery::export() {
            eprintln!("backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args
        .get(1)
        .is_some_and(|s| matches!(s.as_str(), "run" | "history" | "prune"))
    {
        let result = cli::scope(&args[1], &args[2..]).and_then(|scope| match args[1].as_str() {
            "run" => run_command(&scope),
            "history" => history(&scope),
            _ => maintenance(&scope),
        });
        if let Err(error) = result {
            eprintln!("backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).is_some_and(|s| s == "with-lock") {
        let wait = args.get(2).is_some_and(|s| s == "--wait");
        if wait {
            args.remove(2);
        }
        let result = (|| -> Result<i32, String> {
            let provision = args.len() >= 7
                && args[2] == "--provision"
                && name_is_safe(&args[3])
                && args[5] == "--";
            let removal = args.len() >= 6 && args[2] == "--backup-stopped" && args[4] == "--";
            let fleet = args.len() == 9
                && args[2] == "--require-fleet"
                && args[4] == "--"
                && automatic::machine(&args[5..], "automatic");
            let (command_index, requirement) = if fleet {
                (5, None)
            } else if args.len() >= 4 && args[2] == "--" {
                (3, None)
            } else if provision {
                (6, None)
            } else if removal {
                if !name_is_safe(&args[3]) {
                    return Err("invalid removal service name".into());
                }
                (5, None)
            } else if args.len() >= 7 && args[2] == "--require-backup" && args[5] == "--" {
                let since = args[4]
                    .parse::<u128>()
                    .map_err(|_| "invalid backup start time")?;
                if !name_is_safe(&args[3]) {
                    return Err("invalid backup service name".into());
                }
                (6, Some((args[3].as_str(), since)))
            } else {
                return Err("usage: backup-guests with-lock [--wait] [--backup-stopped NAME | --require-backup NAME UNIX_NANOSECONDS] -- COMMAND [ARGS...]".into());
            };
            if removal {
                configured_repository(&args[3])?;
                let discovered = run_plan(Some(&args[3]))?;
                let target = discovered
                    .instances
                    .iter()
                    .find(|service| service.name == args[3])
                    .ok_or("removal target is not a discoverable production service")?;
                if !target.violations.is_empty() {
                    return Err(target.violations.join("; "));
                }
            }
            let root = Path::new("/var/lib/incus-backup/journals");
            let mut store = if automatic::machine(&args[command_index..], "auto-resume") {
                JournalStore::host_recovery(root, wait)?
            } else {
                JournalStore::open_with_wait(root, wait)?
            };
            let records = store.pending()?;
            if records
                .iter()
                .any(|point| !matches!(point.phase, Phase::Cleaned | Phase::Abandoned))
            {
                return Err("lifecycle command refused while recovery points are pending".into());
            }
            store.require_no_lifecycle()?;
            if fleet {
                automatic::verify_fleet(&store, &args[3])?;
            }
            if args[command_index] == "scheduled-upgrades" {
                automatic::locked(&mut store, &args[command_index..])?;
                return Ok(0);
            }
            let mut recovery_point = if let Some((name, since)) = requirement {
                let plan = run_plan(Some(name))?;
                let service = plan
                    .instances
                    .iter()
                    .find(|s| s.name == name)
                    .ok_or("backup target missing from production plan")?;
                if !service.violations.is_empty() {
                    return Err(service.violations.join("; "));
                }
                let state = IncusCli::production_local().instance(PROJECT, name)?;
                let binding = if registry::settings()?.is_some() {
                    let registry = registry::all()?;
                    let b = &registry[registry::active(&registry, name)?];
                    b.policy(service)?;
                    Some(b.identity(service)?)
                } else {
                    None
                };
                Some(records.iter().filter(|record|record.binding==binding && fresh_backup(record, name, &state.id, &service.volumes, since))
                    .max_by_key(|record| backup_time(record).unwrap_or_default())
                    .ok_or("no fresh, verified backup for this instance and its current volumes; complete pending backup recovery, then retry rotation")?
                    .recovery_point.clone())
            } else {
                None
            };
            store.inherit_lock()?;
            let id = format!(
                "lifecycle-{}-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos(),
                std::process::id()
            );
            if provision {
                registry::provision(&args[3], &args[4], false)?;
            }
            store.begin_lifecycle(&id, &args[command_index..])?;
            if removal {
                // Capture a deliberately stopped service, so the ordinary backup
                // contract never resumes it during upload. No post-capture writes
                // can be discarded by the removal worker.
                let name = &args[3];
                let before = IncusCli::production_local().instance(PROJECT, name)?;
                if before.ephemeral || !matches!(before.status.as_str(), "Running" | "Stopped") {
                    return Err(
                        "removal requires a non-ephemeral running or stopped production service"
                            .into(),
                    );
                }
                if before.status == "Running" {
                    IncusCli::production_local().stop_gracefully(PROJECT, name)?;
                }
                let since = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos();
                store.permit_lifecycle(&id)?;
                run_backup_locked(&store, Some(name), None, CaptureMode::Full)?;
                let plan = run_plan(Some(name))?;
                let service = plan
                    .instances
                    .iter()
                    .find(|s| s.name == *name)
                    .ok_or("removal backup target missing")?;
                let after = IncusCli::production_local().instance(PROJECT, name)?;
                if after.id != before.id
                    || after.status != "Stopped"
                    || !service.violations.is_empty()
                {
                    return Err("service changed during its final removal backup".into());
                }
                recovery_point = Some(
                    store
                        .pending()?
                        .iter()
                        .filter(|record| {
                            fresh_backup(record, name, &after.id, &service.volumes, since)
                        })
                        .max_by_key(|record| backup_time(record).unwrap_or_default())
                        .ok_or("final removal backup was not completed and verified")?
                        .recovery_point
                        .clone(),
                );
            }
            let mut command = Command::new(&args[command_index]);
            command
                .args(&args[command_index + 1..])
                .env_remove("INCUS_BACKUP_RECOVERY_POINT")
                .env_remove("INCUS_FLEET_VERIFIED");
            if fleet {
                command.env("INCUS_FLEET_VERIFIED", "1");
            }
            if let Some(point) = &recovery_point {
                command.env("INCUS_BACKUP_RECOVERY_POINT", point);
            }
            let status = command.status().map_err(|e| e.to_string())?;
            if status.success() {
                if provision {
                    registry::provision(&args[3], &args[4], true)?;
                }
                if let Some((name, _)) = requirement {
                    if registry::settings()?.is_some() {
                        registry::refresh(name)?;
                    }
                }
                if removal
                    && registry::settings()?.is_some()
                    && run_plan(Some(&args[3]))?.instances.is_empty()
                {
                    let mut records = registry::all()?;
                    let index = registry::active(&records, &args[3])?;
                    records[index].retire()?;
                }
                store.resolve_lifecycle(&id)?;
            } else {
                eprintln!("{}", store.lifecycle_guidance(&id));
                // An approved pool move survives successful fenced recovery.
                // Rebind only after this trial returned to the verified root
                // and released its network. Keep the failure marker for review.
                if let (Some((name, _)), Some(point)) = (requirement, recovery_point) {
                    let guest: serde_json::Value =
                        query(&format!("/1.0/instances/{name}?project={PROJECT}"))?;
                    let cfg = &guest["config"];
                    if guest["status"] == "Running"
                        && cfg["user.service.backup-point"] == point
                        && cfg["user.service.failed-upgrade"].is_string()
                        && cfg["user.service.previous-image"].is_string()
                        && cfg["user.service.previous-image"] == cfg["volatile.base_image"]
                        && cfg["user.service.isolation"].is_null()
                        && cfg["user.service.network-release"].is_null()
                        && cfg["user.service.restoring"].is_null()
                        && registry::settings()?.is_some()
                    {
                        registry::refresh(name)?;
                    }
                }
            }
            Ok(status.code().unwrap_or(1))
        })();
        match result {
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("backup: {error}");
                std::process::exit(1);
            }
        }
    }
    if args.len() == 3 && args[1] == "resolve-lifecycle" {
        let result =
            JournalStore::host_recovery(Path::new("/var/lib/incus-backup/journals"), false)
                .and_then(|store| store.resolve_lifecycle(&args[2]));
        if let Err(error) = result {
            eprintln!("backup: {error}");
            std::process::exit(1);
        }
        println!("lifecycle resolved by operator");
        return;
    }
    if args.len() == 4 && args[1] == "abandon-capture" {
        let result = if name_is_safe(&args[2]) {
            abandon(PROJECT, &args[2], &args[3])
        } else {
            Err("abandon-capture requires NAME POINT".into())
        };
        if let Err(error) = result {
            eprintln!("backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args[1..] == ["verify", "--help"] {
        println!("backup-guests verify [NAME] [--compare] [--wait]\n\nBy default read all encrypted data, including retained points. --compare instead hashes the latest local snapshots against authenticated archive metadata without remote volume readback. Full checks report chunk counts and remote Borg traffic. This can take hours.\nNAME limits the check to one live per-instance repository. Omit for the fleet.\nFleet checks use up to verificationWorkers concurrent repositories (default 4).\nFull checks allow unrelated backups. Snapshot comparison excludes captures.\n--wait queues for the lifecycle and repository locks.");
        return;
    }
    if args.get(1).is_some_and(|cmd| cmd == "verify") || args[1..] == ["compact"] {
        let result = if args[1] == "verify" {
            cli::scope("verify", &args[2..]).and_then(|scope| {
                load_environment()?;
                verify_backup(scope.wait, scope.name.as_deref(), scope.compare)
            })
        } else {
            // Compaction never silently acquires the host append-only credential.
            (|| {
                let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
                store.require_no_lifecycle()?;
                if store
                    .pending()?
                    .iter()
                    .any(|p| !matches!(p.phase, Phase::Cleaned | Phase::Abandoned))
                {
                    return Err("compaction refused while captures are pending".into());
                }
                BorgClient::new(&borg_repository()?)?.reuse_ssh()?.compact()
            })()
        };
        if let Err(error) = result {
            eprintln!("backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    eprintln!("{HELP}");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_roots_are_excluded_only_while_stopped_and_fenced() {
        let mut instance = fixture_instance(CONTAINER);
        instance.status = "Stopped".into();
        instance
            .expanded_config
            .insert("boot.autostart".into(), "false".into());
        instance
            .expanded_config
            .insert("user.service.restore-retained".into(), "archive".into());
        assert!(retained_restore(&instance).unwrap());
        instance.status = "Running".into();
        assert!(retained_restore(&instance).is_err());
        instance.status = "Stopped".into();
        instance.expanded_devices.as_mut().unwrap().insert(
            "eth0".into(),
            BTreeMap::from([("type".into(), "nic".into())]),
        );
        assert!(retained_restore(&instance).is_err());
        instance.expanded_devices.as_mut().unwrap().remove("eth0");
        instance.project = None;
        assert!(retained_restore(&instance).is_err());
    }

    #[test]
    fn repository_credential_is_single_line_ssh_url() {
        assert_eq!(
            parse_repository_credential("ssh://backup@backup.example.test/./repo\n").unwrap(),
            "ssh://backup@backup.example.test/./repo"
        );
        for value in [
            "ssh://backup@backup.example.test/./repo",
            "ssh://backup@backup.example.test/./repo\nextra\n",
            "ssh://backup@backup.example.test/./repo\r\n",
            "file:///tmp/repo\n",
        ] {
            assert!(parse_repository_credential(value).is_err());
        }
    }

    #[test]
    fn capacity_rejects_exhaustion_and_invalid_accounting() {
        assert!(capacity_ok(1000, 800, 100));
        assert!(!capacity_ok(1000, 901, 10));
        assert!(!capacity_ok(1000, 800, 201));
        assert!(!capacity_ok(0, 0, 0));
        assert!(!capacity_ok(1000, 1001, 0));
    }

    fn fixture_instance(json: &str) -> Instance {
        metadata(json.as_bytes()).unwrap()
    }

    const CONTAINER: &str = r#"{
      "metadata": {
        "name":"app", "project":"prod", "type":"container",
        "status":"Running", "ephemeral":false,
        "expanded_devices": {
          "root":{"type":"disk","path":"/","pool":"fast"},
          "persist":{"type":"disk","path":"/persist","pool":"fast","source":"app-persist"},
          "data":{"type":"disk","path":"/data","pool":"bulk","source":"external"}
        }
      }
    }"#;

    #[test]
    fn parses_expanded_devices_and_excludes_external_mounts() {
        let plan = plan_instance(&fixture_instance(CONTAINER));
        assert!(plan.violations.is_empty());
        assert_eq!(plan.volumes.len(), 1);
        assert_eq!(plan.volumes[0].mount, "/persist");
        assert_eq!(plan.excluded_devices.len(), 2);
        assert!(plan.excluded_devices.iter().any(|d| d.mount == "/data"));
        assert!(plan.excluded_devices.iter().any(|d| d.mount == "/"));
    }

    #[test]
    fn protected_data_requires_an_exact_device_and_source() {
        let mut instance = fixture_instance(&CONTAINER.replace("external", "app-data"));
        let plan = plan_instance(&instance);
        assert!(plan.violations.is_empty());
        assert!(plan
            .volumes
            .iter()
            .any(|v| v.source == "app-data" && v.mount == "/data"));
        let devices = instance.expanded_devices.as_mut().unwrap();
        let disk = devices.remove("data").unwrap();
        devices.insert("other".into(), disk);
        assert!(!plan_instance(&instance).violations.is_empty());
    }

    #[test]
    fn unbacked_data_is_validated_but_excluded() {
        let mut instance = fixture_instance(&CONTAINER.replace("external", "app-data"));
        let key = "user.service.data-backup";
        instance.expanded_config.insert(key.into(), "false".into());
        let plan = plan_instance(&instance);
        assert!(plan.violations.is_empty());
        assert_eq!(plan.volumes.len(), 1);
        assert_eq!(plan.volumes[0].mount, "/persist");
        instance.expanded_config.insert(key.into(), "no".into());
        assert!(!plan_instance(&instance).violations.is_empty());
        instance.expanded_config.insert(key.into(), "false".into());
        instance.expanded_devices.as_mut().unwrap().remove("data");
        assert!(!plan_instance(&instance).violations.is_empty());
    }

    #[test]
    fn rejects_unsafe_persistence_caching() {
        let mut instance = fixture_instance(CONTAINER);
        instance
            .expanded_devices
            .as_mut()
            .unwrap()
            .get_mut("persist")
            .unwrap()
            .insert("io.cache".into(), "unsafe".into());
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("unsafe filesystem caching")));
    }

    #[test]
    fn rejects_ephemeral_production_without_selecting_it_for_backup() {
        let mut instance = fixture_instance(CONTAINER);
        instance.ephemeral = true;
        let plan = plan_instance(&instance);
        assert!(plan.violations.iter().any(|v| v.contains("ephemeral")));
    }

    #[test]
    fn missing_project_fails_closed() {
        let mut instance = fixture_instance(CONTAINER);
        instance.project = None;
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("project")));
    }

    #[test]
    fn missing_or_duplicate_primary_mount_fails() {
        let mut instance = fixture_instance(CONTAINER);
        let devices = instance.expanded_devices.as_mut().unwrap();
        let primary = devices.remove("persist").unwrap();
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("required /persist")));
        let devices = instance.expanded_devices.as_mut().unwrap();
        devices.insert("persist".into(), primary.clone());
        devices.insert("other".into(), primary);
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("duplicate mount")));
    }

    #[test]
    fn vm_requires_virtiofs_on_both_volumes() {
        let mut instance = fixture_instance(CONTAINER);
        instance.kind = "virtual-machine".into();
        let devices = instance.expanded_devices.as_mut().unwrap();
        devices.insert(
            "persist-data".into(),
            BTreeMap::from([
                ("type".into(), "disk".into()),
                ("path".into(), "/persist-data".into()),
                ("pool".into(), "bulk".into()),
                ("source".into(), "app-persist-data".into()),
            ]),
        );
        let plan = plan_instance(&instance);
        assert_eq!(
            plan.violations
                .iter()
                .filter(|v| v.contains("VirtioFS"))
                .count(),
            2
        );
        for device in instance.expanded_devices.as_mut().unwrap().values_mut() {
            if device
                .get("path")
                .is_some_and(|p| p.starts_with("/persist"))
            {
                device.insert("io.bus".into(), "virtiofs".into());
            }
        }
        let plan = plan_instance(&instance);
        assert!(plan.violations.is_empty());
        assert_eq!(plan.volumes.len(), 2);
    }

    #[test]
    fn plans_both_persistent_volumes_on_fast() {
        let mut instance = fixture_instance(CONTAINER);
        instance.expanded_devices.as_mut().unwrap().insert(
            "persist-data".into(),
            BTreeMap::from([
                ("type".into(), "disk".into()),
                ("path".into(), "/persist-data".into()),
                ("pool".into(), "fast".into()),
                ("source".into(), "app-persist-data".into()),
            ]),
        );
        let plan = plan_instance(&instance);
        assert!(plan.violations.is_empty());
        assert_eq!(plan.volumes.len(), 2);
        assert!(plan.volumes.iter().all(|volume| volume.pool == "fast"));
        assert_ne!(plan.volumes[0].source, plan.volumes[1].source);
    }

    #[test]
    fn rejects_wrong_pool_and_dependent_volume() {
        let mut instance = fixture_instance(CONTAINER);
        instance
            .expanded_devices
            .as_mut()
            .unwrap()
            .get_mut("persist")
            .unwrap()
            .insert("pool".into(), "other".into());
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("pool must be fast")));
        let persist = instance
            .expanded_devices
            .as_mut()
            .unwrap()
            .get_mut("persist")
            .unwrap();
        persist.insert("pool".into(), "fast".into());
        persist.insert("dependent".into(), "true".into());
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("dependent")));
    }

    #[test]
    fn rejects_nested_external_mount_and_reused_volume() {
        let mut instance = fixture_instance(CONTAINER);
        instance.expanded_devices.as_mut().unwrap().insert(
            "nested".into(),
            BTreeMap::from([
                ("type".into(), "disk".into()),
                ("path".into(), "/persist/shared".into()),
                ("pool".into(), "bulk".into()),
                ("source".into(), "external".into()),
            ]),
        );
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("nested")));
        let devices = instance.expanded_devices.as_mut().unwrap();
        devices.remove("nested");
        let mut secondary = devices.get("persist").unwrap().clone();
        secondary.insert("path".into(), "/persist-data".into());
        devices.insert("persist-data".into(), secondary);
        assert!(plan_instance(&instance)
            .violations
            .iter()
            .any(|v| v.contains("same volume")));
    }

    #[test]
    fn validates_zfs_filesystem_and_exclusive_owner() {
        let plan = plan_instance(&fixture_instance(CONTAINER));
        let volume = &plan.volumes[0];
        let mut details: Volume = metadata(
            br#"{
          "name":"app-persist", "project":"prod", "type":"custom", "content_type":"filesystem",
          "config":{}, "used_by":["/1.0/instances/app?project=prod"]
        }"#,
        )
        .unwrap();
        let mut pool: Pool = metadata(
            br#"{
          "name":"fast", "driver":"zfs", "config":{}
        }"#,
        )
        .unwrap();
        assert!(validate_volume_metadata(volume, "app", &details, &pool).is_ok());
        details
            .used_by
            .as_mut()
            .unwrap()
            .push("/1.0/instances/other?project=prod".into());
        assert!(validate_volume_metadata(volume, "app", &details, &pool).is_err());
        details.used_by.as_mut().unwrap().pop();
        pool.config
            .as_mut()
            .unwrap()
            .insert("volume.zfs.block_mode".into(), "true".into());
        assert!(validate_volume_metadata(volume, "app", &details, &pool).is_err());
        pool.config.as_mut().unwrap().clear();
        details.content_type = "block".into();
        assert!(validate_volume_metadata(volume, "app", &details, &pool).is_err());
    }

    #[test]
    fn redacted_pool_config_fails_with_explicit_violation() {
        let plan = plan_instance(&fixture_instance(CONTAINER));
        let volume = &plan.volumes[0];
        let details: Volume = metadata(
            br#"{"name":"app-persist","project":"prod","type":"custom",
                 "content_type":"filesystem","config":{},
                 "used_by":["/1.0/instances/app?project=prod"]}"#,
        )
        .unwrap();
        let pool: Pool = metadata(br#"{"name":"fast","driver":"zfs","config":null}"#).unwrap();
        assert_eq!(
            validate_volume_metadata(volume, "app", &details, &pool).unwrap_err(),
            "/persist: pool config unavailable"
        );
    }

    #[test]
    fn rejects_unsafe_names_before_command_construction() {
        for name in ["", "../../etc/passwd", "app?project=test", "a b"] {
            assert!(!name_is_safe(name));
        }
        assert!(name_is_safe("app_1"));
    }
    #[test]
    fn rotation_requires_a_fresh_cleaned_backup_of_the_current_instance_and_volumes() {
        let volumes = vec![PlannedVolume {
            device: "persist".into(),
            mount: "/persist".into(),
            pool: "fast".into(),
            source: "app-persist".into(),
        }];
        let mut record = Journal {
            binding: None,
            window: None,
            schema_version: 1,
            project: "prod".into(),
            instance: "app".into(),
            instance_kind: "container".into(),
            instance_id: "uuid".into(),
            original_status: "Running".into(),
            recovery_point: "backup-guests-100-1".into(),
            snapshots: vec![SnapshotIntent {
                pool: "fast".into(),
                volume: "app-persist".into(),
                snapshot: "backup-guests-100-1".into(),
            }],
            phase: Phase::Cleaned,
        };
        let mut instance = plan_instance(&fixture_instance(CONTAINER));
        instance
            .identity
            .insert("volatile.uuid".into(), "uuid".into());
        instance.volumes.retain(|v| v.mount == "/persist");
        let mut identity = backup_guests::journal::BackupIdentity {
            service_id: "a".repeat(32),
            repository_id: "b".repeat(64),
            revision: "c".repeat(40),
            image: "d".repeat(64),
        };
        record.binding = Some(identity.clone());
        let last = |id: &backup_guests::journal::BackupIdentity| {
            last_matching_capture(std::slice::from_ref(&record), &instance, id)
        };
        assert_eq!(last(&identity), Some(100));
        let candidate = |enabled, signed, additional: Option<Journal>| {
            let mut journals = vec![record.clone()];
            journals.extend(additional);
            manual_candidate(enabled, signed, &journals, &instance, &identity).is_some()
        };
        assert!(candidate(true, true, None));
        assert!(!candidate(false, true, None));
        assert!(!candidate(true, false, None));
        let mut pending = record.clone();
        pending.phase = Phase::Resumed;
        assert!(!candidate(true, true, Some(pending.clone())));
        pending.instance = "other".into();
        assert!(candidate(true, true, Some(pending)));
        identity.revision = "e".repeat(40);
        assert_eq!(last(&identity), None);
        instance.identity.insert(
            "user.service.backup-point".into(),
            record.recovery_point.clone(),
        );
        let source = |journal: &Journal, id: &backup_guests::journal::BackupIdentity| {
            rotation_source(std::slice::from_ref(journal), &instance, id).is_some()
        };
        assert!(source(&record, &identity));
        let mut moved = record.clone();
        moved.snapshots[0].pool = "bulk".into();
        assert!(paired_source(std::slice::from_ref(&moved), &instance, &identity).is_some());
        assert!(!source(&moved, &identity));
        assert!(!fresh_backup(&moved, "app", "uuid", &volumes, 100));
        let mut other = identity.clone();
        other.repository_id = "f".repeat(64);
        assert!(!source(&record, &other));
        record.window = Some("night".into());
        assert!(source(&record, &identity));
        assert!(!fresh_backup(&record, "app", "uuid", &volumes, 100));
        record.window = None;
        assert!(fresh_backup(&record, "app", "uuid", &volumes, 100));
        assert!(!fresh_backup(&record, "app", "uuid", &volumes, 101));
        assert!(!fresh_backup(&record, "app", "other-uuid", &volumes, 100));
        record.phase = Phase::Archived;
        assert!(!fresh_backup(&record, "app", "uuid", &volumes, 100));
        record.phase = Phase::Cleaned;
        record.snapshots[0].volume = "other-persist".into();
        assert!(!source(&record, &identity));
        assert!(!fresh_backup(&record, "app", "uuid", &volumes, 100));
    }
}
