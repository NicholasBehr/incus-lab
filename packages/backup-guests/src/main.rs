mod cli;
mod credential_recovery;
use backup_guests::archive::{BorgClient, Manifest};
use backup_guests::incus_api::query;
use backup_guests::incus_backend::IncusCli;
use backup_guests::journal::{Journal, JournalStore, Phase, SnapshotIntent};
use backup_guests::snapshot::{resume_if_needed, CaptureBatch, SnapshotBackend};
use backup_guests::staging::Stage;
use backup_guests::timed;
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

fn check_capacity(instance: &PlannedInstance) -> Result<(), String> {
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
    }
    Ok(())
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
    let expected_pool = if path == "/persist" {
        "fast"
    } else {
        "fast or bulk"
    };
    let pool = device
        .get("pool")
        .ok_or_else(|| format!("{path}: missing pool"))?;
    if (path == "/persist" && pool != "fast")
        || (path == "/persist-data" && pool != "fast" && pool != "bulk")
    {
        return Err(format!("{path}: pool must be {expected_pool}, got {pool}"));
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
    let mut mounts = BTreeSet::new();
    for (name, device) in devices {
        if device.get("type").map(String::as_str) != Some("disk") {
            continue;
        }
        let path = device.get("path").map(String::as_str).unwrap_or("");
        if path == "/persist" || path == "/persist-data" {
            if !mounts.insert(path.to_owned()) {
                plan.violations.push(format!("duplicate mount at {path}"));
                continue;
            }
            match device_candidate(instance, name, path, device) {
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

fn validate_volume(
    volume: &PlannedVolume,
    instance: &str,
    pools: &mut BTreeMap<String, Pool>,
) -> Result<(), String> {
    let volume_path = format!(
        "/1.0/storage-pools/{}/volumes/custom/{}?project=prod",
        volume.pool, volume.source
    );
    let details: Volume = query(&volume_path)?;
    let pool = match pools.entry(volume.pool.clone()) {
        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(query(&format!("/1.0/storage-pools/{}", volume.pool))?)
        }
    };
    validate_volume_metadata(volume, instance, &details, pool)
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
    let mut pools = BTreeMap::new();
    let instances: Vec<Instance> = query("/1.0/instances?recursion=1&project=prod")?;
    let mut plans = Vec::new();
    let mut retained_instances = Vec::new();
    for instance in &instances {
        if retained_restore(instance)? {
            retained_instances.push(instance.name.clone());
            continue;
        }
        // Check every retained fence even during scoped discovery.
        if only.is_some_and(|name| instance.name != name) {
            continue;
        }
        let mut plan = plan_instance(instance);
        if plan.violations.is_empty() {
            for volume in &plan.volumes {
                if let Err(error) = validate_volume(volume, &instance.name, &mut pools) {
                    plan.violations.push(error);
                }
            }
        }
        plans.push(plan);
    }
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
        None => borg.committed_manifest(journal, host)?,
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
            backend.delete_snapshot(&journal.project, volume)?;
        }
    }
    let mut cleaned = journal.clone();
    cleaned.phase = Phase::Cleaned;
    store.advance(&cleaned)?;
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
    timed("cleaning up verified persistence snapshots", || {
        cleanup_archived(store, borg, &archived, host, Some(manifest))
    })?;
    println!("archived {archive}");
    Ok(())
}

fn run_backup_locked(
    store: &JournalStore,
    only: Option<&str>,
    approved: Option<&Plan>,
) -> Result<(), String> {
    store.require_no_lifecycle()?;
    let plan = selected_plan(only)?;
    if approved.is_some_and(|approved| *approved != plan) {
        return Err("backup discovery changed after approval; retry".into());
    }
    let mut failures = Vec::new();
    let repository = borg_repository()?;
    let borg = BorgClient::new(&repository)?.reuse_ssh()?;
    let host = host_name()?;
    let host = host.as_str();
    let runtime = Path::new("/run/incus-backup");
    fs::create_dir_all(runtime).map_err(|error| format!("create runtime directory: {error}"))?;
    fs::set_permissions(runtime, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("protect runtime directory: {error}"))?;
    let backend = IncusCli::production_local();
    let mut verified = Default::default();
    let mut replayed = BTreeSet::new();
    let (mut batch, pending) = CaptureBatch::open(store)?;
    let pending: Vec<_> = pending
        .into_iter()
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
        replayed.insert(journal.instance.clone());
        let result = (|| -> Result<(), String> {
            if counts[&journal.instance] != 1 {
                return Err("multiple pending recovery points".into());
            }
            let instance = plan
                .instances
                .iter()
                .find(|instance| instance.name == journal.instance)
                .ok_or("pending service missing from plan")?;
            if !instance.violations.is_empty() {
                return Err(instance.violations.join("; "));
            }
            if journal.phase == Phase::Archived {
                return cleanup_archived(store, &borg, &journal, host, None);
            }
            let journal = match journal.phase {
                Phase::Snapshotted => resume_if_needed(store, &backend, &journal)?,
                Phase::Resumed => journal.clone(),
                _ => return Err("capture requires manual reconciliation".into()),
            };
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
        let first_image = plan
            .instances
            .iter()
            .find(|p| p.violations.is_empty())
            .and_then(|p| p.identity.get("volatile.base_image"))
            .cloned();
        let capture = move || {
            let mut capture_errors = Vec::new();
            for instance in &plan.instances {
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
                    check_capacity(instance)?;
                    let state = backend.instance(PROJECT, &instance.name)?;
                    if state.kind != instance.kind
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
                        if send.send(captured).is_err() {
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
        for captured in receive {
            if let Err(error) = archive_one(&mut verified, store, &borg, &captured, host) {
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
}

fn verify_backup(wait: bool) -> Result<(), String> {
    let repository = borg_repository()?;
    let borg = BorgClient::new(&repository)?;
    let _store = JournalStore::open_with_wait(Path::new("/var/lib/incus-backup/journals"), wait)?;
    borg.verify_data()?;
    println!("Borg repository data verified");
    Ok(())
}

fn maintenance(scope: &cli::Scope) -> Result<(), String> {
    load_environment()?;
    let store =
        JournalStore::open_with_wait(Path::new("/var/lib/incus-backup/journals"), scope.wait)?;
    store.require_no_lifecycle()?;
    let borg = BorgClient::new(&borg_repository()?)?.reuse_ssh()?;
    let journals = store.pending()?;
    if journals
        .iter()
        .any(|p| !matches!(p.phase, Phase::Cleaned | Phase::Abandoned))
    {
        return Err("maintenance refused while recovery points are pending".into());
    }
    let host = host_name()?;
    let only = scope.name.as_deref();
    let mut snapshots = backup_guests::local::snapshots(PROJECT, Some(&journals))?;
    snapshots.retain(|s| only.is_none_or(|name| s.instance == name));
    let preview = borg.prune(&host, only, true)?;
    for report in &preview.reports {
        println!("{report}");
    }
    backup_guests::local::prune(&host, &snapshots, &preview.retained, true)?;
    if scope.plan {
        return Ok(());
    }
    confirm(
        "Apply this Borg retention and local snapshot cleanup",
        scope.yes,
    )?;
    let mut current = backup_guests::local::snapshots(PROJECT, Some(&store.pending()?))?;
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
        let retained = borg.apply_retention(&host, only, &preview)?;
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

fn run_command(scope: &cli::Scope) -> Result<(), String> {
    let root = Path::new("/var/lib/incus-backup/journals");
    let store = if !scope.plan || root.exists() {
        Some(JournalStore::open_with_wait(root, scope.wait)?)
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
    println!(
        "{}",
        serde_json::to_string_pretty(&preview).map_err(|e| e.to_string())?
    );
    if scope.plan {
        return if plan.instances.iter().any(|i| !i.violations.is_empty()) {
            Err("backup plan contains contract violations".into())
        } else {
            Ok(())
        };
    }
    for instance in &plan.instances {
        if instance.violations.is_empty() {
            check_capacity(instance)?;
        }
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
    )
}

fn history(scope: &cli::Scope) -> Result<(), String> {
    load_environment()?;
    let client = BorgClient::new(&borg_repository()?)?;
    let points = client.history(scope.name.as_deref(), scope.verify)?;
    if scope.name.is_some() && points.is_empty() {
        return Err("requested production service has no Borg history".into());
    }
    let mut failures = Vec::new();
    for (point, checked) in &points {
        let m = &point.manifest;
        if !scope.json {
            println!(
                "{}/{}/{} {} {} revision={} image={} {}",
                m.host,
                m.project,
                m.instance,
                m.recovery_metadata.capture_timestamp_unix,
                m.instance_type,
                m.recovery_metadata
                    .configuration_revision
                    .as_deref()
                    .unwrap_or("unknown"),
                m.recovery_metadata.root_image,
                match &checked {
                    Ok(()) if scope.verify => "data verified",
                    Ok(()) => "metadata checked; data not verified",
                    Err(_) => "FAILED",
                }
            );
            println!("  {}", point.archive);
        }
        if let Err(error) = checked {
            failures.push(format!("{}: {error}", point.archive));
        }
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
    let borg = BorgClient::new(&borg_repository()?)?.reuse_ssh()?;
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

fn fresh_backup(
    record: &Journal,
    name: &str,
    instance_id: &str,
    volumes: &[PlannedVolume],
    since: u128,
) -> bool {
    record.project == PROJECT
        && record.instance == name
        && record.instance_id == instance_id
        && record.phase == Phase::Cleaned
        && backup_time(record).is_some_and(|time| time >= since)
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

fn configured_repository() -> Result<(), String> {
    load_environment()?;
    BorgClient::new(&borg_repository()?)?.preflight()
}

const HELP: &str = "backup-guests manages recovery points and restores services.

  run [NAME] [--plan | --yes [--wait]]
  history [NAME] [--verify] [--json]
  restore PROJECT [NAME [POINT]] [--list | --plan] [--yes-data-loss] [--replacement-image FINGERPRINT]
  prune [NAME] [--plan | --yes [--wait]]
  remove NAME [--yes-data-loss]
  verify [--wait]
  compact
  recovery-export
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
        if let Err(error) = backup_guests::lifecycle::restore::run(&args[1..]) {
            eprintln!("backup-guests: {error}");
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
            eprintln!("backup-guests: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2 && args[1] == "recovery-export" {
        if let Err(error) = credential_recovery::export() {
            eprintln!("backup-guests: {error}");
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
            eprintln!("backup-guests: {error}");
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
            let removal = args.len() >= 6 && args[2] == "--backup-stopped" && args[4] == "--";
            let (command_index, requirement) = if args.len() >= 4 && args[2] == "--" {
                (3, None)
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
                configured_repository()?;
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
            let mut store =
                JournalStore::open_with_wait(Path::new("/var/lib/incus-backup/journals"), wait)?;
            let records = store.pending()?;
            if records
                .iter()
                .any(|point| !matches!(point.phase, Phase::Cleaned | Phase::Abandoned))
            {
                return Err("lifecycle command refused while recovery points are pending".into());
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
                Some(records.iter().filter(|record| fresh_backup(record, name, &state.id, &service.volumes, since))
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
                run_backup_locked(&store, Some(name), None)?;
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
                .env_remove("INCUS_BACKUP_RECOVERY_POINT");
            if let Some(point) = recovery_point {
                command.env("INCUS_BACKUP_RECOVERY_POINT", point);
            }
            let status = command.status().map_err(|e| e.to_string())?;
            if status.success() {
                store.resolve_lifecycle(&id)?;
            } else {
                eprintln!("{}", store.lifecycle_guidance(&id));
            }
            Ok(status.code().unwrap_or(1))
        })();
        match result {
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("backup-guests: {error}");
                std::process::exit(1);
            }
        }
    }
    if args.len() == 3 && args[1] == "resolve-lifecycle" {
        let result = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))
            .and_then(|store| store.resolve_lifecycle(&args[2]));
        if let Err(error) = result {
            eprintln!("backup-guests: {error}");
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
            eprintln!("backup-guests: {error}");
            std::process::exit(1);
        }
        return;
    }
    let wait_for_verify = matches!(&args[1..], [cmd, flag] if cmd == "verify" && flag == "--wait");
    if wait_for_verify || (args.len() == 2 && matches!(args[1].as_str(), "verify" | "compact")) {
        let result = if args[1] == "verify" {
            load_environment().and_then(|()| verify_backup(wait_for_verify))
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
            eprintln!("backup-guests: {error}");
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
            .insert("pool".into(), "bulk".into());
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
        assert!(fresh_backup(&record, "app", "uuid", &volumes, 100));
        assert!(!fresh_backup(&record, "app", "uuid", &volumes, 101));
        assert!(!fresh_backup(&record, "app", "other-uuid", &volumes, 100));
        record.phase = Phase::Archived;
        assert!(!fresh_backup(&record, "app", "uuid", &volumes, 100));
        record.phase = Phase::Cleaned;
        record.snapshots[0].volume = "other-persist".into();
        assert!(!fresh_backup(&record, "app", "uuid", &volumes, 100));
    }
}
