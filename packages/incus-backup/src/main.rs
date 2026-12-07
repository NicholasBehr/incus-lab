use incus_backup::archive::BorgClient;
use incus_backup::incus_backend::IncusCli;
use incus_backup::journal::{Journal, JournalStore, Phase, SnapshotIntent};
use incus_backup::snapshot::{capture, resume_if_needed, SnapshotBackend};
use incus_backup::staging::Stage;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const PROJECT: &str = "prod";

#[derive(Debug, Deserialize)]
struct Instance {
    name: String,
    project: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    status: String,
    ephemeral: bool,
    expanded_devices: Option<BTreeMap<String, BTreeMap<String, String>>>,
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

#[derive(Debug, Serialize)]
struct ExcludedDevice {
    device: String,
    mount: String,
    reason: &'static str,
}

#[derive(Debug, Serialize)]
struct PlannedInstance {
    name: String,
    kind: String,
    status: String,
    volumes: Vec<PlannedVolume>,
    excluded_devices: Vec<ExcludedDevice>,
    violations: Vec<String>,
}

#[derive(Debug, Serialize)]
struct Plan {
    schema_version: u32,
    project: &'static str,
    instances: Vec<PlannedInstance>,
}

fn metadata<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let json: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let payload = json.get("metadata").unwrap_or(&json);
    serde_json::from_value(payload.clone()).map_err(|e| e.to_string())
}

fn query(path: &str) -> Result<Vec<u8>, String> {
    let result = Command::new("incus")
        .args(["--force-local", "query", path])
        .output()
        .map_err(|e| format!("cannot execute incus: {e}"))?;
    if !result.status.success() {
        return Err(format!(
            "incus query failed for {path}: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    Ok(result.stdout)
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

fn validate_volume(volume: &PlannedVolume, instance: &str) -> Result<(), String> {
    let volume_path = format!(
        "/1.0/storage-pools/{}/volumes/custom/{}?project=prod",
        volume.pool, volume.source
    );
    let details: Volume = metadata(&query(&volume_path)?)?;
    let pool_path = format!("/1.0/storage-pools/{}", volume.pool);
    let pool: Pool = metadata(&query(&pool_path)?)?;
    validate_volume_metadata(volume, instance, &details, &pool)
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

fn run_plan() -> Result<Plan, String> {
    let instances: Vec<Instance> = metadata(&query("/1.0/instances?recursion=1&project=prod")?)?;
    let mut plans = Vec::new();
    for instance in &instances {
        let mut plan = plan_instance(instance);
        if plan.violations.is_empty() {
            for volume in &plan.volumes {
                if let Err(error) = validate_volume(volume, &instance.name) {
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
    })
}

fn archive_one(
    store: &JournalStore,
    borg: &BorgClient,
    journal: &Journal,
    host: &str,
) -> Result<(), String> {
    let root = Path::new("/run/incus-backup");
    let stage_path = root.join(format!("{}-{}", journal.instance, journal.recovery_point));
    let stage = Stage::prepare(journal, host, &stage_path)?;
    let archive = borg.archive_and_record(store, journal, host, stage.path())?;
    stage.close()?;
    println!("archived {archive}");
    Ok(())
}

fn run_backup() -> Result<(), String> {
    let plan = run_plan()?;
    for instance in &plan.instances {
        if !instance.violations.is_empty() {
            return Err(format!(
                "{} violates the service contract: {}",
                instance.name,
                instance.violations.join("; ")
            ));
        }
    }
    let repository = std::env::var("BORG_REPO").map_err(|_| "BORG_REPO is required")?;
    let borg = BorgClient::new(&repository)?;
    borg.preflight()?;
    let host = Command::new("hostname")
        .arg("-s")
        .output()
        .map_err(|error| format!("read hostname: {error}"))?;
    if !host.status.success() {
        return Err("hostname command failed".into());
    }
    let host = String::from_utf8(host.stdout).map_err(|error| error.to_string())?;
    let host = host.trim();
    if !name_is_safe(host) {
        return Err("unsafe host name".into());
    }
    let runtime = Path::new("/run/incus-backup");
    fs::create_dir_all(runtime).map_err(|error| format!("create runtime directory: {error}"))?;
    fs::set_permissions(runtime, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("protect runtime directory: {error}"))?;
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    let backend = IncusCli::production_local();
    let mut replayed = BTreeSet::new();
    for journal in store.pending()? {
        if journal.phase == Phase::Archived {
            continue;
        }
        if !plan
            .instances
            .iter()
            .any(|instance| instance.name == journal.instance)
        {
            return Err(format!(
                "pending service missing from plan: {}",
                journal.instance
            ));
        }
        if !replayed.insert(journal.instance.clone()) {
            return Err(format!(
                "multiple pending recovery points: {}",
                journal.instance
            ));
        }
        let journal = match journal.phase {
            Phase::Snapshotted => resume_if_needed(&store, &backend, &journal)?,
            Phase::Resumed => journal,
            _ => {
                return Err(format!(
                    "capture requires manual reconciliation: {}",
                    journal.instance
                ))
            }
        };
        archive_one(&store, &borg, &journal, host)?;
    }
    for instance in &plan.instances {
        if replayed.contains(&instance.name) {
            continue;
        }
        let state = backend.instance(PROJECT, &instance.name)?;
        if state.kind != instance.kind || state.status != instance.status || state.ephemeral {
            return Err(format!("{} changed since planning", instance.name));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs();
        let point = format!("incus-backup-{now}-{}", std::process::id());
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
        let captured = capture(&store, &backend, &intent)?;
        archive_one(&store, &borg, &captured, host)?;
    }
    Ok(())
}

fn verify_backup() -> Result<(), String> {
    let repository = std::env::var("BORG_REPO").map_err(|_| "BORG_REPO is required")?;
    let borg = BorgClient::new(&repository)?;
    let _store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    borg.verify_data()?;
    println!("Borg repository data verified");
    Ok(())
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 2 || !matches!(args[1].as_str(), "plan" | "run" | "verify") {
        eprintln!("usage: incus-backup <plan|run|verify>");
        std::process::exit(2);
    }
    if args[1] == "verify" {
        if let Err(error) = verify_backup() {
            eprintln!("incus-backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args[1] == "run" {
        if let Err(error) = run_backup() {
            eprintln!("incus-backup: {error}");
            std::process::exit(1);
        }
        return;
    }
    match run_plan() {
        Ok(plan) => {
            let invalid = plan
                .instances
                .iter()
                .any(|instance| !instance.violations.is_empty());
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).expect("plan serializes")
            );
            if invalid {
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("incus-backup: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
