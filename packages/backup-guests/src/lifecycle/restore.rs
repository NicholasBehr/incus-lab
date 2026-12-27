use super::*;
use crate::archive::BorgClient;
use crate::recovery::{ImageRecord, PrivateDirectory, RecoveryPoint};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Plan {
    repository_id: String,
    archive_id: String,
    image_id: Option<String>,
    point: RecoveryPoint,
    target_image: String,
    image: ImageRecord,
    spec: Spec,
    archived: Value,
    current: Option<Value>,
    profile: Value,
    volumes: BTreeMap<String, Value>,
    pools: BTreeMap<String, Value>,
    retained_name: String,
}
fn borg(multiple_operations: bool) -> Result<BorgClient> {
    let repository = match (std::env::var_os("BORG_REPO"), std::env::var_os("BORG_REPO_FILE")) {
        (Some(value), None) => value.into_string().map_err(|_| "invalid BORG_REPO")?,
        (None, Some(path)) => {
            let value = fs::read_to_string(path)?;
            require(value.starts_with("ssh://") && value.ends_with('\n') && !value[..value.len()-1].bytes().any(|b|b.is_ascii_whitespace() || b.is_ascii_control()), "invalid Borg repository credential file")?;
            value[..value.len()-1].to_owned()
        },
        _ => return Err("provide separate recovery credentials using BORG_REPO (or BORG_REPO_FILE), BORG_PASSCOMMAND and BORG_RSH; see docs/restore.md".into()),
    };
    let mut client = BorgClient::new(&repository)?;
    if let Ok(id) = std::env::var("BORG_EXPECTED_REPOSITORY_ID") {
        client = client.pinned(&id);
    }
    Ok(if multiple_operations {
        client.reuse_ssh()?
    } else {
        client
    })
}
fn choose<T>(items: &[T], describe: impl Fn(&T) -> String, prompt: &str) -> Result<usize> {
    require(!items.is_empty(), "no matching recovery points")?;
    require(
        io::stdin().is_terminal(),
        "interactive selection needs a terminal; use --list or specify NAME POINT --plan to inspect a recovery",
    )?;
    for (i, item) in items.iter().enumerate() {
        println!("{}. {}", i + 1, describe(item));
    }
    print!("{prompt}: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let index: usize = answer.trim().parse().map_err(|_| "selection cancelled")?;
    require(index > 0 && index <= items.len(), "invalid selection")?;
    Ok(index - 1)
}
fn inventory(values: &Value, name: &str) -> Result<Option<Value>> {
    let matches: Vec<_> = values
        .as_array()
        .ok_or("invalid instance inventory")?
        .iter()
        .filter(|i| i["name"] == name)
        .collect();
    require(matches.len() <= 1, "ambiguous instance inventory")?;
    matches.first().map(|i| state(i)).transpose()
}
fn state(instance: &Value) -> Result<Value> {
    require(
        instance["type"] == "container" || instance["type"] == "virtual-machine",
        "unknown instance type",
    )?;
    let mut result = json!({"name":instance["name"], "type":instance["type"], "ephemeral":instance["ephemeral"],
        "status":instance["status"], "config":instance["config"], "expanded_config":instance["expanded_config"],
        "devices":instance["devices"], "expanded_devices":instance["expanded_devices"], "profiles":instance["profiles"]});
    for field in ["config", "expanded_config"] {
        if let Some(settings) = result[field].as_object_mut() {
            settings.retain(|key, _| {
                !key.starts_with("volatile.")
                    || [
                        "volatile.uuid",
                        "volatile.uuid.generation",
                        "volatile.base_image",
                        "volatile.idmap.base",
                        "volatile.idmap.current",
                        "volatile.idmap.next",
                    ]
                    .contains(&key.as_str())
                    || key.ends_with(".hwaddr")
            });
        }
    }
    Ok(result)
}
fn image_identity(
    record: &ImageRecord,
    repository: &str,
    kind: &str,
    revision: &str,
    instance_type: &str,
) -> Result<()> {
    require(
        record.instance_type == instance_type
            && record
                .properties
                .get("user.service.repository")
                .map(String::as_str)
                == Some(repository)
            && record
                .properties
                .get("user.service.kind")
                .map(String::as_str)
                == Some(kind)
            && record
                .properties
                .get("user.service.revision")
                .map(String::as_str)
                == Some(revision),
        "recovery image provenance differs from backup and configured repository",
    )
}
fn local_image(value: &str) -> Result<Option<Value>> {
    let images = query("prod", "images?recursion=1")?;
    Ok(images
        .as_array()
        .ok_or("invalid image inventory")?
        .iter()
        .find(|i| i["fingerprint"] == value)
        .cloned())
}
fn ensure_safe_instance(instance: &Value, name: &str, kind: &str, spec: &Spec) -> Result<()> {
    let config = &instance["expanded_config"];
    require(
        instance["name"] == name
            && instance["type"] == spec.instance_type
            && instance["ephemeral"] == false
            && config["user.service.project"] == "prod"
            && config["user.service.kind"] == kind
            && matches!(instance["status"].as_str(), Some("Running" | "Stopped")),
        "restore requires the same non-ephemeral production service",
    )?;
    let settings = config.as_object().ok_or("missing instance config")?;
    require(
        !settings.keys().any(|k| {
            k.starts_with("raw.")
                || k.starts_with("linux.kernel_modules")
                || k.starts_with("security.syscalls")
        }) && config["snapshots.schedule"]
            .as_str()
            .unwrap_or("")
            .is_empty(),
        "low-level overrides or scheduled root snapshots block automatic restore",
    )?;
    if spec.instance_type == "container" {
        require(
            config["security.privileged"].as_str().unwrap_or("false") == "false",
            "privileged containers cannot be restored automatically",
        )?;
    }
    validate_devices(instance, name, spec)
}
fn volume_metadata(pool: &str, name: &str) -> Result<Option<Value>> {
    let volumes = query(
        "prod",
        &format!("storage-pools/{pool}/volumes/custom?recursion=1"),
    )?;
    Ok(volumes
        .as_array()
        .ok_or("invalid volume inventory")?
        .iter()
        .find(|v| v["name"] == name)
        .cloned())
}
fn validate_volume(value: &Value, owner: Option<&str>) -> Result<()> {
    require(
        value["content_type"] == "filesystem"
            && value["type"] == "custom"
            && value["config"]["zfs.block_mode"]
                .as_str()
                .unwrap_or("false")
                == "false"
            && value["config"]["security.shifted"]
                .as_str()
                .unwrap_or("false")
                == "false",
        "restore needs unshifted ZFS filesystem volumes",
    )?;
    let expected = owner.map_or(json!([]), |name| {
        json!([format!("/1.0/instances/{name}?project=prod")])
    });
    require(
        value["used_by"] == expected,
        "volume is shared or has an unexpected owner",
    )
}
fn build_plan(
    config: &Config,
    client: &BorgClient,
    source: crate::recovery::RestoreSource,
    retained_name: String,
) -> Result<Plan> {
    let crate::recovery::RestoreSource {
        repository_id,
        archive_id,
        image_id,
        point,
        instance: archived,
    } = source;
    let manifest = &point.manifest;
    require(
        manifest.project == "prod" && name(&manifest.instance),
        "restore only accepts production archives and canonical service names",
    )?;
    let m = &manifest.recovery_metadata;
    let original = m.root_image.as_str();
    let revision = m
        .configuration_revision
        .as_deref()
        .ok_or("backup has no source revision")?;
    require(
        archived["config"]["volatile.base_image"] == original
            && archived["config"]["user.service.revision"] == revision,
        "archived source identity differs from recovery metadata",
    )?;
    let kind = archived["config"]["user.service.kind"]
        .as_str()
        .ok_or("backup lacks service kind")?;
    require(
        name(kind) && hex(revision, &[40, 64]) && hex(original, &[64]),
        "invalid backup source identity",
    )?;
    let spec = recovery_spec(config, kind, revision).map_err(|e| format!("cannot read pinned {kind} deployment at {revision}: {e}\nFetch that exact commit into {} as {}; do not substitute the current branch.", config.checkout.display(), config.fetch_user))?;
    require(
        spec.instance_type == manifest.instance_type,
        "backup and pinned definition disagree on instance type",
    )?;
    ensure_safe_instance(&archived, &manifest.instance, kind, &spec)?;
    spec.check_render_host("prod")?;
    spec.check_media("prod")?;
    let target = original;
    require(hex(target, &[64]), "root image must be a full fingerprint")?;
    let image = if let Some(local) = local_image(target)? {
        ImageRecord {
            schema_version: 1,
            fingerprint: target.into(),
            instance_type: local["type"].as_str().ok_or("missing image type")?.into(),
            properties: serde_json::from_value(local["properties"].clone())?,
            files: vec![],
        }
    } else if point.image_retained {
        client.retained_image(original)?
    } else {
        return Err(format!("image {target} is unavailable locally and has no retained image archive.\nRecover the exact original artifact at Git revision {revision}, import it, then retry.").into());
    };
    image_identity(
        &image,
        &config.repository,
        kind,
        revision,
        &spec.instance_type,
    )?;
    let instances = query("prod", "instances?recursion=1")?;
    let current = inventory(&instances, &manifest.instance)?;
    if let Some(current) = &current {
        ensure_safe_instance(current, &manifest.instance, kind, &spec)?;
    }
    require(
        inventory(&instances, &retained_name)?.is_none(),
        "retained instance name already exists",
    )?;
    let profile = query("prod", &format!("profiles/{}", spec.profile))?;
    let profile =
        json!({"name":profile["name"],"config":profile["config"],"devices":profile["devices"]});
    let mut effective = profile["config"]
        .as_object()
        .ok_or("missing profile config")?
        .clone();
    effective.extend(
        archived["config"]
            .as_object()
            .ok_or("missing captured config")?
            .clone(),
    );
    let ordinary = |settings: &serde_json::Map<String, Value>| -> BTreeMap<String, Value> {
        settings
            .iter()
            .filter(|(key, _)| !key.starts_with("volatile.") && !key.starts_with("image."))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    require(
        ordinary(&effective)
            == ordinary(
                archived["expanded_config"]
                    .as_object()
                    .ok_or("missing expanded config")?,
            ),
        "profile settings differ from backup; review them before restoring",
    )?;
    // Match the captured profile, rather than silently adopting changed networking.
    require(
        archived["profiles"] == json!([spec.profile]),
        "multiple or changed profiles require manual restore",
    )?;
    for (key, device) in profile["devices"]
        .as_object()
        .ok_or("missing profile devices")?
    {
        if device["type"] == "nic" {
            require(
                archived["expanded_devices"][key] == *device,
                "profile networking differs from backup; review it before restoring",
            )?;
        } else {
            require(
                key == "root" && device["type"] == "disk" && device["pool"] == "fast",
                "unsupported profile device",
            )?;
        }
    }
    // A restore keeps the fenced instance and its volumes. Charge the whole
    // incoming set against live project limits, including archived overrides.
    let mut incoming = spec.clone();
    incoming.cpu = effective
        .get("limits.cpu")
        .and_then(Value::as_str)
        .ok_or("missing archived CPU limit")?
        .to_owned();
    incoming.memory = effective
        .get("limits.memory")
        .and_then(Value::as_str)
        .ok_or("missing archived memory limit")?
        .to_owned();
    incoming.volumes.clear();
    let mut volumes = BTreeMap::new();
    let mut pools = BTreeMap::new();
    if spec.scratch.is_some() {
        let source = format!("{}-scratch", manifest.instance);
        let previous = volume_metadata("fast", &source)?;
        if let Some(v) = &previous {
            validate_volume(v, current.as_ref().map(|_| manifest.instance.as_str()))?;
        }
        require(
            current.is_none() || previous.is_some(),
            "missing current scratch volume",
        )?;
        require(
            volume_metadata("fast", &format!("{retained_name}-scratch"))?.is_none(),
            "retained scratch already exists",
        )?;
        volumes.insert(source, previous.unwrap_or(Value::Null));
    }
    for volume in &manifest.volumes {
        let role = volume.mount.trim_start_matches('/');
        require(
            spec.volumes().iter().any(|(r, _)| *r == role),
            "backup volume is absent from pinned definition",
        )?;
        let pool = query("prod", &format!("storage-pools/{}", volume.pool))?;
        require(
            pool["driver"] == "zfs"
                && pool["config"]["volume.zfs.block_mode"]
                    .as_str()
                    .unwrap_or("false")
                    == "false",
            "destination pool must use ZFS filesystems",
        )?;
        pools.insert(
            volume.pool.clone(),
            json!({"name":pool["name"],"driver":pool["driver"],"config":pool["config"]}),
        );
        let previous = volume_metadata(&volume.pool, &volume.source)?;
        if let Some(value) = &previous {
            validate_volume(value, current.as_ref().map(|_| manifest.instance.as_str()))?;
        }
        if current.is_some() {
            require(
                previous.is_some(),
                "current persistence missing; reconcile before restore",
            )?;
        }
        let archived_properties = m
            .volume_properties
            .get(&volume.source)
            .ok_or("backup lacks volume properties")?;
        require(
            archived_properties
                .get("security.shifted")
                .map(String::as_str)
                .unwrap_or("false")
                == "false",
            "shifted backup volume needs manual recovery",
        )?;
        let size = archived_properties
            .get("size")
            .ok_or("backup volume lacks explicit quota")?;
        require(bytes(size)? > 0, "invalid backup quota")?;
        require(
            incoming
                .volumes
                .insert(
                    role.into(),
                    Volume {
                        pool: volume.pool.clone(),
                        size: size.clone(),
                    },
                )
                .is_none(),
            "duplicate archived volume role",
        )?;
        if spec.instance_type == "container" {
            require(
                archived_properties.get("volatile.idmap.last").is_some(),
                "container backup lacks volume UID/GID mapping; use manual recovery",
            )?;
        }
        require(
            volume_metadata(&volume.pool, &format!("{retained_name}-{role}"))?.is_none(),
            "retained volume name already exists",
        )?;
        volumes.insert(volume.source.clone(), previous.unwrap_or(Value::Null));
    }
    require(
        manifest.volumes.len() == spec.volumes().len(),
        "backup volume set differs from pinned deployment",
    )?;
    storage::validate_layout(&incoming.volumes)?;
    if let Some(capabilities) = &config.capabilities {
        capabilities.check(&incoming)?;
    }
    storage::check_create("prod", &incoming)?;
    // VM mmap is an operator declaration: fail closed if the host wrapper has no exact opt-in.
    if spec.instance_type == "virtual-machine" {
        validate_virtiofs_opt_in(
            &manifest.instance,
            &manifest
                .volumes
                .iter()
                .map(|v| v.mount.trim_start_matches('/').to_owned())
                .collect::<Vec<_>>(),
        )?;
    }
    let target_image = target.to_owned();
    Ok(Plan {
        repository_id,
        archive_id,
        image_id,
        point,
        target_image,
        image,
        spec,
        archived,
        current,
        profile,
        volumes,
        pools,
        retained_name,
    })
}
fn validate_virtiofs_opt_in(name: &str, roles: &[String]) -> Result<()> {
    let entries: Value = serde_json::from_slice(
        &fs::read("/etc/incus-exclusive-virtiofs.json").map_err(|_| {
            "VM recovery requires the host's explicit exclusive VirtioFS configuration"
        })?,
    )?;
    require(
        entries.as_array().is_some_and(|values| {
            values.iter().any(|v| {
                v["project"] == "prod"
                    && v["instance"] == name
                    && roles.iter().all(|role| {
                        v["devices"]
                            .as_array()
                            .is_some_and(|devices| devices.contains(&json!(role)))
                    })
            })
        }),
        "VM persistence is not explicitly opted into exclusive mmap",
    )
}
pub fn capture_time(seconds: u64) -> String {
    let Ok(seconds) = libc::time_t::try_from(seconds) else {
        return "unknown".into();
    };
    let mut value = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::gmtime_r(&seconds, value.as_mut_ptr()) }.is_null() {
        return "unknown".into();
    }
    let value = unsafe { value.assume_init() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        value.tm_year + 1900,
        value.tm_mon + 1,
        value.tm_mday,
        value.tm_hour,
        value.tm_min,
        value.tm_sec
    )
}
fn show(plan: &Plan) -> Result<()> {
    let m = &plan.point.manifest.recovery_metadata;
    println!(
        "Service: {}/{} (backup host {})",
        plan.point.manifest.project, plan.point.manifest.instance, plan.point.manifest.host
    );
    println!("Recovery point: {}", plan.point.archive);
    println!("Capture time: {}", capture_time(m.capture_timestamp_unix));
    println!(
        "Current revision: {}",
        plan.current
            .as_ref()
            .and_then(|i| i["config"]["user.service.revision"].as_str())
            .unwrap_or("new instance")
    );
    println!(
        "Source revision: {}",
        m.configuration_revision.as_deref().unwrap_or("unknown")
    );
    println!(
        "Root: {} -> {}",
        plan.current
            .as_ref()
            .and_then(|i| i["config"]["volatile.base_image"].as_str())
            .unwrap_or("new instance"),
        plan.target_image
    );
    println!(
        "Image source: {}",
        if plan.image.files.is_empty() {
            "local Incus image"
        } else {
            "off-host image archive (verified before import)"
        }
    );

    println!(
        "Borg extracts directly into fresh volumes. The service stays offline during extraction."
    );
    for v in &plan.point.manifest.volumes {
        println!("Restore {} into fresh {}/{}", v.mount, v.pool, v.source);
    }
    println!(
        "Existing instance/volumes, when present, will be retained under {}.",
        plan.retained_name
    );
    if let Some(size) = &plan.spec.scratch {
        println!("Recreate /scratch empty on fast ({size}). No scratch data is archived.");
    }
    if plan.spec.media.is_some() {
        println!("Reattach independent bulk/media. Its contents are not restored.");
    }
    println!("Pool capacity (recovery copies data into fresh volumes):");
    for pool in plan.pools.keys() {
        let resources = query("prod", &format!("storage-pools/{pool}/resources"))?;
        let total = resources["space"]["total"]
            .as_u64()
            .ok_or("pool capacity unavailable")?;
        let used = resources["space"]["used"]
            .as_u64()
            .ok_or("pool usage unavailable")?;
        let available = total.checked_sub(used).ok_or("invalid pool accounting")?;
        println!("  {pool}: available {available} bytes; total {total} bytes; used {used} bytes");
    }
    println!("DATA-LOSS WARNING: writes after the selected recovery point will not appear in the restored service. External data is excluded.");
    println!("Confirmation also acknowledges that the original Tailscale identity is fenced on every other host.");
    Ok(())
}
fn import_image(plan: &Plan, client: &BorgClient) -> Result<()> {
    if local_image(&plan.target_image)?.is_none() {
        let directory = PrivateDirectory::new("service-restore-image")?;
        let record = client.extract_image(&plan.target_image, &directory.0)?;
        require(
            record == plan.image,
            "image metadata changed since approval",
        )?;
        let mut command = incus("prod");
        command.args(["image", "import"]);
        for file in &record.files {
            command.arg(directory.0.join(file));
        }
        execute(&mut command)?;
        require(
            local_image(&plan.target_image)?.is_some(),
            "import did not produce the expected fingerprint",
        )?;
        // Properties assigned after the original build are not part of its hash.
        let mut command = incus("prod");
        command
            .args(["image", "edit", &plan.target_image])
            .stdin(Stdio::piped());
        let mut child = command.spawn()?;
        serde_json::to_writer(
            child.stdin.take().ok_or("missing image edit input")?,
            &json!({"properties":record.properties, "public":false, "auto_update":false, "expires_at":"0001-01-01T00:00:00Z"}),
        )?;
        require(
            child.wait()?.success(),
            "restored image metadata could not be applied",
        )?;
    }
    let local = local_image(&plan.target_image)?.ok_or("image disappeared")?;
    let m = &plan.point.manifest.recovery_metadata;
    let record = ImageRecord {
        schema_version: 1,
        fingerprint: plan.target_image.clone(),
        instance_type: local["type"].as_str().ok_or("missing image type")?.into(),
        properties: serde_json::from_value(local["properties"].clone())?,
        files: vec![],
    };
    image_identity(
        &record,
        &config()?.repository,
        plan.archived["config"]["user.service.kind"]
            .as_str()
            .unwrap(),
        m.configuration_revision.as_deref().unwrap(),
        &plan.spec.instance_type,
    )
}
fn retain_current(plan: &Plan) -> Result<()> {
    let name = &plan.point.manifest.instance;
    if let Some(current) = &plan.current {
        if current["status"] == "Running" {
            // The pre-restore backup has just restarted this VM. An ACPI
            // power event sent during early boot can be lost. Wait for the
            // agent to report guest processes before requesting shutdown.
            // A broken guest may never start its agent, so still attempt a
            // graceful stop after a bounded wait. Never force a power-off.
            if plan.spec.instance_type == "virtual-machine" {
                for _ in 0..30 {
                    if query("prod", &format!("instances/{name}/state"))
                        .is_ok_and(|state| state["processes"].as_i64().is_some_and(|n| n > 0))
                    {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            execute(incus("prod").args(["stop", name, "--timeout", "120"]))?;
        }
        require(
            query("prod", &format!("instances/{name}"))?["status"] == "Stopped",
            "guest must be stopped before volume changes",
        )?;
        set("prod", name, &["boot.autostart=false".into()])?;
        // Preserve the root as a fenced instance, together with its old volumes.
        execute(incus("prod").args(["rename", name, &plan.retained_name]))?;
        for (key, d) in current["expanded_devices"].as_object().unwrap() {
            if d["type"] == "nic" {
                if current["devices"][key].is_object() {
                    execute(incus("prod").args([
                        "config",
                        "device",
                        "remove",
                        &plan.retained_name,
                        key,
                    ]))?;
                }
                execute(incus("prod").args([
                    "config",
                    "device",
                    "add",
                    &plan.retained_name,
                    key,
                    "none",
                ]))?;
            }
        }
    }
    if plan.spec.scratch.is_some() {
        let source = format!("{name}-scratch");
        if !plan.volumes[&source].is_null() {
            let saved = format!("{}-scratch", plan.retained_name);
            if plan.current.is_some() {
                execute(incus("prod").args([
                    "config",
                    "device",
                    "remove",
                    &plan.retained_name,
                    "scratch",
                ]))?;
            }
            execute(incus("prod").args(["storage", "volume", "rename", "fast", &source, &saved]))?;
            if plan.current.is_some() {
                plan.spec
                    .attach_aux("prod", &plan.retained_name, "scratch")?;
            }
        }
    }
    for v in &plan.point.manifest.volumes {
        if plan.volumes[&v.source].is_null() {
            continue;
        }
        let role = v.mount.trim_start_matches('/');
        if plan.current.is_some() {
            execute(incus("prod").args(["config", "device", "remove", &plan.retained_name, role]))?;
        }
        let saved = format!("{}-{role}", plan.retained_name);
        execute(incus("prod").args(["storage", "volume", "rename", &v.pool, &v.source, &saved]))?;
        if plan.current.is_some() {
            let mut c = incus("prod");
            c.args([
                "config",
                "device",
                "add",
                &plan.retained_name,
                role,
                "disk",
                &format!("pool={}", v.pool),
                &format!("source={saved}"),
                &format!("path={}", v.mount),
            ]);
            if plan.spec.instance_type == "virtual-machine" {
                c.arg("io.bus=virtiofs");
            }
            execute(&mut c)?;
        }
    }
    if plan.current.is_some() {
        set(
            "prod",
            &plan.retained_name,
            &[format!(
                "user.service.restore-retained={}",
                plan.point.archive
            )],
        )?;
    }
    Ok(())
}
fn dataset(pool: &Value, project: &str, source: &str) -> Result<String> {
    let base = pool["config"]["zfs.pool_name"]
        .as_str()
        .or_else(|| pool["config"]["source"].as_str())
        .ok_or("missing ZFS backing dataset")?;
    require(
        !base.is_empty()
            && base.split('/').all(|p| {
                !p.is_empty()
                    && p != "."
                    && p != ".."
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            }),
        "unsafe ZFS dataset",
    )?;
    Ok(format!("{base}/custom/{project}_{source}"))
}
fn mount_volume(plan: &Plan, stage: &Path, v: &crate::archive::ManifestVolume) -> Result<PathBuf> {
    let name = &plan.point.manifest.instance;
    require(
        query("prod", &format!("instances/{name}"))?["status"] == "Stopped",
        "refusing to populate a running guest's volume",
    )?;
    let details = volume_metadata(&v.pool, &v.source)?.ok_or("destination volume missing")?;
    validate_volume(&details, Some(name))?;
    let target = PathBuf::from(format!(
        "/var/lib/incus/storage-pools/{}/custom/prod_{}",
        v.pool, v.source
    ));
    require(
        fs::symlink_metadata(&target)?.is_dir(),
        "invalid Incus mount directory",
    )?;
    let dataset = dataset(&plan.pools[&v.pool], "prod", &v.source)?;
    require(
        String::from_utf8(output(cmd("zfs").args([
            "list",
            "-H",
            "-t",
            "filesystem",
            "-o",
            "name",
            &dataset,
        ]))?)?
        .trim()
            == dataset,
        "destination is not the expected ZFS filesystem",
    )?;
    let mounted = cmd("findmnt")
        .args(["-n", "-o", "SOURCE", "--mountpoint"])
        .arg(&target)
        .output()?;
    require(
        mounted.status.code() == Some(1) && mounted.stdout.is_empty(),
        "destination is already mounted; inspect it before restoring",
    )?;
    execute(cmd("mount").args(["-t", "zfs", &dataset]).arg(&target))?;
    // Leave a failed copy mounted for inspection: the lifecycle marker blocks
    // subsequent backup/maintenance and the guest has never been started.
    require(
        String::from_utf8(output(
            cmd("findmnt")
                .args(["-n", "-o", "SOURCE", "--mountpoint"])
                .arg(&target),
        )?)?
        .trim()
            == dataset,
        "mounted dataset differs from plan",
    )?;
    require(
        fs::read_dir(&target)?.next().is_none(),
        "destination volume is not empty",
    )?;
    let bind = stage.join(&v.archive_path);
    fs::create_dir(&bind)?;
    execute(cmd("mount").arg("--bind").arg(&target).arg(&bind))?;
    require(
        String::from_utf8(output(
            cmd("findmnt")
                .args(["-n", "-o", "SOURCE", "--mountpoint"])
                .arg(&bind),
        )?)?
        .trim()
            == dataset,
        "unexpected restore bind source",
    )?;
    Ok(target)
}

fn validate_markers(plan: &Plan, stage: &Path) -> Result<()> {
    for v in &plan.point.manifest.volumes {
        let marker = stage.join(&v.archive_path).join(".incus-service-volume");
        require(
            fs::symlink_metadata(&marker)
                .map_err(|e| {
                    format!(
                        "cannot inspect {}/.incus-service-volume in recovery point {}: {e}",
                        v.mount, plan.point.archive
                    )
                })?
                .is_file(),
            "recovery volume marker is missing or not a regular file",
        )?;
        require(
            fs::read_to_string(&marker)?.trim_end_matches('\n')
                == format!(
                    "prod:{}:{}:{}",
                    plan.point.manifest.instance,
                    v.mount.trim_start_matches('/'),
                    v.source
                ),
            "recovery volume marker does not match the planned service",
        )?;
    }
    Ok(())
}

fn finish_volume(plan: &Plan, v: &crate::archive::ManifestVolume, target: PathBuf) -> Result<()> {
    execute(cmd("sync").arg("-f").arg(&target))?;
    execute(cmd("umount").arg(&target))?;
    if plan.spec.instance_type == "container" {
        let properties = &plan.point.manifest.recovery_metadata.volume_properties[&v.source];
        let old_map = properties
            .get("volatile.idmap.last")
            .ok_or("missing archived UID/GID mapping")?;
        // Incus translates inode ownership and ACLs from this archived host map
        // to the fresh instance's map on first attachment/start.
        let mapping: Value = serde_json::from_str(old_map)?;
        require(mapping.is_array(), "invalid archived idmap")?;
        execute(incus("prod").args([
            "storage",
            "volume",
            "set",
            &v.pool,
            &v.source,
            &format!("volatile.idmap.last={old_map}"),
        ]))?;
    }
    Ok(())
}
fn restore_config(archived: &Value) -> Result<BTreeMap<String, String>> {
    // Preserve the reviewed local overrides. Incus filters profile settings by
    // instance type; replaying expanded config as overrides incorrectly sends
    // inherited VM-only keys (e.g. secureboot) to containers.
    let mut result = BTreeMap::new();
    for (key, value) in archived["config"]
        .as_object()
        .ok_or("missing captured instance config")?
    {
        if !key.starts_with("volatile.")
            && !key.starts_with("image.")
            && !key.starts_with("user.service.")
        {
            result.insert(
                key.clone(),
                value
                    .as_str()
                    .ok_or("non-string instance config")?
                    .to_owned(),
            );
        }
    }
    Ok(result)
}
fn provision(plan: &Plan, client: &BorgClient) -> Result<()> {
    let name = &plan.point.manifest.instance;
    let m = &plan.point.manifest.recovery_metadata;
    for v in &plan.point.manifest.volumes {
        let size = &m.volume_properties[&v.source]["size"];
        execute(incus("prod").args([
            "storage",
            "volume",
            "create",
            &v.pool,
            &v.source,
            "--type",
            "filesystem",
            "zfs.block_mode=false",
            &format!("size={size}"),
        ]))?;
    }
    let mut command = incus("prod");
    command.args([
        "init",
        &plan.target_image,
        name,
        "--profile",
        &plan.spec.profile,
        "-d",
        "root,pool=fast",
        "-d",
        &format!("root,size={}", plan.spec.root_size),
    ]);
    if plan.spec.instance_type == "virtual-machine" {
        command.arg("--vm");
    }
    for (key, value) in restore_config(&plan.archived)? {
        command.args(["-c", &format!("{key}={value}")]);
    }
    command.args([
        "-c",
        "boot.autostart=false",
        "-c",
        "snapshots.schedule=",
        "-c",
        "user.service.project=prod",
        "-c",
        &format!(
            "user.service.kind={}",
            plan.archived["config"]["user.service.kind"]
                .as_str()
                .unwrap()
        ),
        "-c",
        &format!(
            "user.service.revision={}",
            m.configuration_revision.as_deref().unwrap()
        ),
    ]);
    execute(&mut command)?;
    plan.spec.attach_render_device("prod", name)?;
    for v in &plan.point.manifest.volumes {
        let mut c = incus("prod");
        c.args([
            "config",
            "device",
            "add",
            name,
            v.mount.trim_start_matches('/'),
            "disk",
            &format!("pool={}", v.pool),
            &format!("source={}", v.source),
            &format!("path={}", v.mount),
        ]);
        if plan.spec.instance_type == "virtual-machine" {
            c.arg("io.bus=virtiofs");
        }
        execute(&mut c)?;
    }
    // Never recursively remove a staging tree containing mounted service data.
    // On failure the lifecycle marker and mounts stay available for inspection.
    let stage = std::mem::ManuallyDrop::new(PrivateDirectory::new("service-restore-data")?);
    fs::create_dir(stage.0.join("volumes"))?;
    let mut mounted = Vec::new();
    for v in &plan.point.manifest.volumes {
        mounted.push((v, mount_volume(plan, &stage.0, v)?));
    }
    client.extract_pinned(
        &plan.point,
        &plan.repository_id,
        &plan.archive_id,
        &stage.0,
        false,
    )?;
    validate_markers(plan, &stage.0)?;
    for (v, target) in mounted {
        execute(cmd("umount").arg(stage.0.join(&v.archive_path)))?;
        finish_volume(plan, v, target)?;
    }
    drop(std::mem::ManuallyDrop::into_inner(stage));
    plan.spec.provision_auxiliary("prod", name)?;
    let restored = query("prod", &format!("instances/{name}"))?;
    ensure_safe_instance(
        &restored,
        name,
        plan.archived["config"]["user.service.kind"]
            .as_str()
            .unwrap(),
        &plan.spec,
    )?;
    execute(incus("prod").args(["start", name]))?;
    if plan.spec.scratch.is_some() {
        // The guard prevents application startup before initialization.
        let initialize = || -> Result<()> {
            for _ in 0..30 {
                if incus("prod")
                    .args([
                        "exec",
                        name,
                        "--",
                        "/run/current-system/sw/bin/guest-state",
                        "status",
                    ])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()?
                    .success()
                {
                    plan.spec.initialize_scratch("prod", name)?;
                    return execute(incus("prod").args(["restart", name, "--timeout", "120"]));
                }
                std::thread::sleep(Duration::from_secs(2));
            }
            Err("restored persistence did not become ready".into())
        };
        if let Err(error) = initialize() {
            let _ = execute(incus("prod").args(["stop", name, "--timeout", "120"]));
            return Err(error);
        }
    }
    if let Err(error) = healthy("prod", name, &plan.spec) {
        let _ = execute(incus("prod").args(["stop", name, "--timeout", "120"]));
        return Err(error);
    }
    set(
        "prod",
        name,
        &[format!("user.service.restored-from={}", plan.point.archive)],
    )?;
    if let Some(value) = plan.archived["expanded_config"]["boot.autostart"].as_str() {
        set("prod", name, &[format!("boot.autostart={value}")])?;
    } else {
        execute(incus("prod").args(["config", "unset", name, "boot.autostart"]))?;
    }
    Ok(())
}
fn changed_fields(path: &str, before: &Value, after: &Value, output: &mut Vec<String>) {
    if before == after || output.len() >= 20 {
        return;
    }
    if let (Some(a), Some(b)) = (before.as_object(), after.as_object()) {
        for key in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
            changed_fields(&format!("{path}.{key}"), &before[key], &after[key], output);
        }
    } else {
        output.push(path.trim_start_matches('.').to_owned());
    }
}
fn worker(path: &Path) -> Result<()> {
    require_supervisor()?;
    let metadata = fs::symlink_metadata(path)?;
    require(
        metadata.is_file() && metadata.uid() == 0 && metadata.permissions().mode() & 0o077 == 0,
        "restore plan must be a private root-owned file",
    )?;
    let plan: Plan = serde_json::from_slice(&fs::read(path)?)?;
    let client = borg(true)?;
    let latest = build_plan(
        &config()?,
        &client,
        client.restore_source(&plan.point.archive)?,
        plan.retained_name.clone(),
    )?;
    if plan != latest {
        let mut paths = Vec::new();
        changed_fields(
            "",
            &serde_json::to_value(&plan)?,
            &serde_json::to_value(&latest)?,
            &mut paths,
        );
        return Err(format!(
            "restore inputs changed after approval ({}); inspect a fresh plan",
            paths.join(", ")
        )
        .into());
    }
    let directory = PrivateDirectory::new("service-restore-markers")?;
    client.extract_pinned(
        &plan.point,
        &plan.repository_id,
        &plan.archive_id,
        &directory.0,
        true,
    )?;
    validate_markers(&plan, &directory.0)?;
    import_image(&plan, &client)?;
    // Record durable, credential-free recovery instructions before mutation.
    let records = Path::new("/var/lib/incus-backup/restores");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(records)?;
    File::open(records.parent().ok_or("missing restore record parent")?)?.sync_all()?;
    let metadata = fs::symlink_metadata(records)?;
    require(
        metadata.is_dir() && metadata.uid() == 0 && metadata.permissions().mode() & 0o077 == 0,
        "restore records require a private root-owned directory",
    )?;
    let mut retained_volumes = serde_json::to_value(&plan.point.manifest.volumes)?;
    if plan.spec.scratch.is_some()
        && !plan.volumes[&format!("{}-scratch", plan.point.manifest.instance)].is_null()
    {
        retained_volumes
            .as_array_mut()
            .unwrap()
            .push(json!({"mount":"/scratch","pool":"fast"}));
    }
    let evidence = records.join(format!("restore-{}.json", plan.retained_name));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&evidence)?;
    serde_json::to_writer_pretty(
        &mut file,
        &json!({"archive":plan.point.archive,"service":plan.point.manifest.instance,"retained_instance":plan.retained_name,"volumes":retained_volumes,"image":plan.target_image,"previous_image":plan.current.as_ref().map(|i|&i["config"]["volatile.base_image"]),"pre_restore_recovery_point":std::env::var("INCUS_BACKUP_RECOVERY_POINT").ok()}),
    )?;
    file.sync_all()?;
    File::open(evidence.parent().unwrap())?.sync_all()?;
    retain_current(&plan)?;
    provision(&plan, &client)?;
    println!(
        "Restored {} from {}. Retained resources: {}. Obtain a verified post-restore backup.",
        plan.point.manifest.instance, plan.point.archive, plan.retained_name
    );
    Ok(())
}
enum Point {
    Local {
        host: String,
        instance: String,
        record: Recovery,
        available: bool,
        locations: Vec<String>,
    },
    Archive(RecoveryPoint),
}
impl Point {
    fn service(&self) -> (String, String) {
        match self {
            Self::Local { host, instance, .. } => (host.clone(), instance.clone()),
            Self::Archive(p) => (p.manifest.host.clone(), p.manifest.instance.clone()),
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Local { record, .. } => &record.point,
            Self::Archive(p) => &p.archive,
        }
    }
    fn timestamp(&self) -> u128 {
        match self {
            Self::Local { record, .. } if crate::local::rolling_point(&record.point) => record
                .point
                .split('-')
                .nth(2)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            Self::Local { record, .. } => record
                .point
                .rsplit('-')
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            Self::Archive(p) => {
                u128::from(p.manifest.recovery_metadata.capture_timestamp_unix) * 1_000_000_000
            }
        }
    }
    fn label(&self) -> String {
        let (revision, image, source) = match self {
            Self::Local {
                record, available, ..
            } => (
                record.source.revision.as_str(),
                record.source.image.as_str(),
                if *available {
                    "local snapshots"
                } else {
                    "local snapshots; incomplete or detached, inspect before recovery"
                },
            ),
            Self::Archive(p) => (
                p.manifest
                    .recovery_metadata
                    .configuration_revision
                    .as_deref()
                    .unwrap_or("unknown"),
                p.manifest.recovery_metadata.root_image.as_str(),
                if p.image_retained {
                    "Borg; image retained"
                } else {
                    "Borg; image needs recovery"
                },
            ),
        };
        let location = match self {
            Self::Local { locations, .. } => format!(" | {}", locations.join(", ")),
            Self::Archive(_) => String::new(),
        };
        format!(
            "{} | {} | revision {} | image {} | {}{}",
            self.name(),
            capture_time((self.timestamp() / 1_000_000_000).try_into().unwrap_or(0)),
            revision,
            image,
            source,
            location
        )
    }
}
fn local_point(value: &str) -> bool {
    crate::local::lifecycle_point(value) || crate::local::rolling_point(value)
}
fn local_points(project: &str, selected: Option<&str>) -> Result<Vec<Point>> {
    // This read-only maintenance inventory includes detached/retained copies;
    // only a complete set on canonical devices can be selected for local use.
    let snapshots = crate::local::snapshots(project, None)?;
    let instances = query(project, "instances?recursion=1")?;
    let instances = instances.as_array().ok_or("invalid instance inventory")?;
    let host = fs::read_to_string("/proc/sys/kernel/hostname")?;
    let host = host
        .trim()
        .split('.')
        .next()
        .ok_or("missing local hostname")?
        .to_owned();
    let mut records = BTreeMap::<(String, String), (Recovery, Vec<String>)>::new();
    for snapshot in snapshots {
        let Some(record) = snapshot.record else {
            continue;
        };
        if selected.is_some_and(|name| name != record.instance) {
            continue;
        }
        let entry = records
            .entry((record.instance.clone(), record.point.clone()))
            .or_insert_with(|| (record.clone(), Vec::new()));
        require(
            entry.0 == record,
            "conflicting local snapshot pairing metadata",
        )?;
        entry.1.push(format!(
            "{}/{}",
            snapshot.intent.pool, snapshot.intent.volume
        ));
    }
    let mut points = Vec::new();
    for ((name, _), (record, locations)) in records {
        let available = instances
            .iter()
            .find(|i| i["name"] == name)
            .filter(|i| {
                matches!(i["type"].as_str(), Some("container" | "virtual-machine"))
                    && i["config"]["user.service.project"] == project
                    && i["config"]["volatile.uuid"] == record.source.uuid
                    && !i["config"]["user.service.restore-retained"].is_string()
            })
            .and_then(|i| storage::read(project, &name, i).ok())
            .and_then(|volumes| storage::recovery(project, &name, &record.point, &volumes).ok())
            .is_some_and(|resolved| resolved == record);
        points.push(Point::Local {
            host: host.clone(),
            instance: name,
            record,
            available,
            locations,
        });
    }
    Ok(points)
}
// A pre-upgrade point can include writes made after the safety backup.
// Coalesce only rolling points with identical authenticated manifests and IDs.
fn enrolled(
    points: &mut Vec<Point>,
    catalog: &crate::recovery::RecoveryCatalog,
    id: &str,
    list: bool,
) -> Result<Option<usize>> {
    let mut remote = BTreeMap::new();
    for point in points.iter() {
        if let Point::Archive(p) = point {
            let m = &p.manifest;
            require(
                m.binding
                    .as_ref()
                    .is_some_and(|b| b.service_id == id && b.repository_id == catalog.repository),
                "foreign recovery point in enrolled repository",
            )?;
            require(
                remote.insert(&m.recovery_point, p).is_none(),
                "duplicate capture",
            )?;
        }
    }
    let mut paired = BTreeSet::new();
    let mut usable = BTreeSet::new();
    for point in points.iter() {
        if let Point::Local {
            instance,
            record,
            available,
            ..
        } = point
        {
            let key = &record.point;
            if let Some(p) = remote.get(key) {
                let r = crate::rolling::read(instance, key)?;
                require(
                    r.manifest == p.manifest
                        && catalog.archives.get(&p.archive) == Some(&r.archive_id),
                    "local and archived capture identities differ",
                )?;
                if r.check().is_err() {
                    continue;
                }
            }
            if *available && can_clone(instance, key) {
                usable.insert(key.clone());
                if remote.contains_key(key) {
                    paired.insert(key.clone());
                }
            }
        }
    }
    let archived = remote.into_keys().cloned().collect::<BTreeSet<_>>();
    points.retain(|p| match p {
        Point::Archive(a) => !paired.contains(&a.manifest.recovery_point),
        Point::Local { record, .. } => {
            usable.contains(&record.point) || !archived.contains(&record.point)
        }
    });
    let images = query("prod", "images?recursion=1")?;
    let label = |p: &Point| {
        let (fp, key, local, borg, archived) = match p {
            Point::Local { record, .. } => (
                &record.source.image,
                &record.point,
                usable.contains(&record.point),
                paired.contains(&record.point),
                None,
            ),
            Point::Archive(a) => {
                let m = &a.manifest;
                (
                    &m.recovery_metadata.root_image,
                    &m.recovery_point,
                    false,
                    true,
                    crate::archive::archived_version(&m.recovery_metadata.image_properties),
                )
            }
        };
        let version = images
            .as_array()
            .and_then(|items| items.iter().find(|i| i["fingerprint"] == *fp))
            .and_then(|i| i["properties"]["user.service.version"].as_str())
            .or(archived);
        format!(
            "{:<23} {:<12} {:<5} {:<5} {:.12}  {}",
            capture_time((p.timestamp() / 1_000_000_000) as u64),
            crate::archive::release_label(version),
            if local { "yes" } else { "-" },
            if borg { "yes" } else { "-" },
            fp,
            key
        )
    };
    println!("   CAPTURE (UTC)           VERSION      LOCAL BORG  ROOT          POINT");
    if list {
        for (n, p) in points.iter().enumerate() {
            println!("{}. {}", n + 1, label(p));
        }
        return Ok(None);
    }
    let selected = choose(points, label, "Select recovery point")?;
    if matches!(&points[selected], Point::Local{record,..} if !usable.contains(&record.point)) {
        return Err("local point unavailable".into());
    }
    Ok(Some(selected))
}

pub fn can_clone(name: &str, point: &str) -> bool {
    config()
        .and_then(|c| operation(&c, "prod", name, "rollback", point))
        .and_then(|op| op.plan.check())
        .is_ok()
}

fn recover_local(project: &str, name: &str, point: &str, inspect: bool, yes: bool) -> Result<()> {
    let _pin = if crate::local::rolling_point(point) {
        require(project == "prod", "rolling snapshots require prod")?;
        Some(crate::rolling::pin(name, point)?)
    } else {
        None
    };
    if inspect {
        let op = operation(&config()?, project, name, "rollback", point)?;
        op.plan.check()?;
        println!("{}", op.plan.confirmation_summary()?);
        return Ok(());
    }
    let mut lock = supervisor()?;
    lock.arg("--wait");
    let (source, token) = prepare_root_change(
        &config()?,
        project,
        name,
        "rollback",
        point,
        if yes {
            Consent::Explicit
        } else {
            Consent::Prompt
        },
        &mut lock,
    )?;
    execute(lock.arg("--").arg(std::env::current_exe()?).args([
        "--local-restore-worker",
        project,
        name,
        point,
        &token,
        &serde_json::to_string(&source)?,
    ]))
}

fn supervisor() -> Result<Command> {
    let mut lock = Command::new(std::env::current_exe()?);
    lock.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", "/root")
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .arg("with-lock");
    Ok(lock)
}

pub const HELP: &str = "backup-guests restore prod NAME --latest [--plan]\nbackup-guests restore prod NAME ARCHIVE --service-id SERVICE_ID [--plan]\nbackup-guests restore PROJECT [NAME [POINT]] [--list | --plan] [--yes-data-loss]

Use --list to show recovery points or --plan to inspect the selected restore.
POINT is a local recovery snapshot or an exact Borg archive name.
--latest prefers local ZFS for the current deployment and falls back to its matching Borg archive.
--service-id selects the enrolled writer. Other Borg restores require separate credentials.
Test supports local lifecycle points only.
Restore requires confirmation unless --yes-data-loss is supplied.";

pub fn run(args: &[String]) -> Result<()> {
    require(
        unsafe { libc::geteuid() } == 0,
        "restore must run as root on the Incus host",
    )?;
    if args.first().is_some_and(|s| s == "--local-restore-worker") {
        require_supervisor()?;
        let [_, project, instance, point, token, source] = args else {
            return Err("invalid local restore worker arguments".into());
        };
        require(
            matches!(project.as_str(), "prod" | "test")
                && name(instance)
                && local_point(point)
                && hex(token, &[64]),
            "invalid local restore worker inputs",
        )?;
        let source: Option<BackupSource> = serde_json::from_str(source)?;
        return apply_operation(
            &config()?,
            project,
            instance,
            "rollback",
            point,
            Approvals {
                token: Some(token),
                backup_source: source.as_ref(),
            },
        );
    }
    if args.first().is_some_and(|s| s == "--restore-worker") {
        require(args.len() == 2, "invalid worker arguments")?;
        return worker(Path::new(&args[1]));
    }
    let project = args.get(1).map(String::as_str).ok_or(HELP)?;
    require(
        matches!(project, "prod" | "test"),
        "project must be prod or test",
    )?;
    let mut positional = Vec::new();
    let mut plan_only = false;
    let mut list_only = false;
    let mut yes = false;
    let mut index = 2;
    while index < args.len() {
        match args[index].as_str() {
            "--list" => {
                require(!list_only, "duplicate --list")?;
                list_only = true;
            }
            "--plan" => {
                require(!plan_only, "duplicate --plan")?;
                plan_only = true;
            }
            "--yes-data-loss" => {
                require(!yes, "duplicate --yes-data-loss")?;
                yes = true;
            }
            value => {
                require(!value.starts_with('-'), "unknown restore option")?;
                positional.push(value);
            }
        }
        index += 1;
    }
    require(
        positional.len() <= 2 && positional.first().is_none_or(|value| name(value)),
        "expected a canonical service NAME and optional POINT",
    )?;
    require(
        !list_only || (!plan_only && !yes && positional.len() < 2),
        "--list accepts optional NAME only",
    )?;
    require(
        !(plan_only && yes),
        "--plan and --yes-data-loss are mutually exclusive",
    )?;
    if project == "test" {
        require(
            positional.get(1).is_none_or(|p| local_point(p)),
            "test restore supports local ZFS recovery points only",
        )?;
    }
    if positional.len() == 2 && local_point(positional[1]) {
        return recover_local(project, positional[0], positional[1], plan_only, yes);
    }
    // The registry pins enrolled credentials before re-exec. The unscoped
    // picker continues to require explicit operator credentials.
    let client = if project == "prod"
        && (std::env::var_os("BORG_REPO").is_some() || std::env::var_os("BORG_REPO_FILE").is_some())
    {
        Some(borg(!list_only)?)
    } else {
        None
    };
    if let [service, archive] = positional.as_slice() {
        let client = client.ok_or("Borg recovery credentials required")?;
        let source = client.restore_source(archive)?;
        require(
            source.point.manifest.instance == *service,
            "recovery point belongs to another service",
        )?;
        return restore_archive(client, source, plan_only, yes);
    }
    // Only the main thread owns the Borg reader. The other task inspects
    // local Incus and ZFS state and finishes before any operator prompt.
    let only = positional.first().copied();
    let (mut points, mut catalog) = std::thread::scope(|scope| -> Result<_> {
        let local = scope.spawn(|| local_points(project, only).map_err(|e| e.to_string()));
        let catalog = client
            .as_ref()
            .map(|c| c.recovery_points(only))
            .transpose()?;
        Ok((
            local
                .join()
                .map_err(|_| "local inventory worker failed")??,
            catalog,
        ))
    })?;
    if let Some(remote) = &mut catalog {
        points.extend(remote.points.drain(..).map(Point::Archive));
    } else if project == "prod" {
        progress("For enrolled services run backup restore NAME. Other off-host points require separate credentials. See docs/restore.md.");
    }
    require(!points.is_empty(), "no matching recovery points; for a deleted service or lost host, supply Borg recovery credentials")?;
    points.sort_by_key(|p| std::cmp::Reverse(p.timestamp()));
    let selected = if let Ok(id) = std::env::var("INCUS_RESTORE_CATALOG") {
        let Some(index) = enrolled(
            &mut points,
            catalog.as_ref().ok_or("missing repository")?,
            &id,
            list_only,
        )?
        else {
            return Ok(());
        };
        index
    } else if list_only {
        for point in points {
            let (host, name) = point.service();
            println!("{host}/{project}/{name} | {}", point.label());
        }
        return Ok(());
    } else {
        let services: Vec<_> = points
            .iter()
            .map(Point::service)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let selected = if services.len() == 1 {
            0
        } else {
            choose(
                &services,
                |(host, name)| format!("{host}/{project}/{name}"),
                "Select service",
            )?
        };
        points.retain(|p| p.service() == services[selected]);
        choose(&points, Point::label, "Select recovery point")?
    };
    let point = match points.remove(selected) {
        Point::Local {
            instance,
            record,
            available,
            ..
        } => {
            require(available, "selected local point is incomplete or detached; inspect its volumes or select the explicit Borg recovery point")?;
            return recover_local(project, &instance, &record.point, plan_only, yes);
        }
        Point::Archive(point) => point,
    };
    let client = client.ok_or("Borg recovery credentials required")?;
    let source = client.restore_source(&point.archive)?;
    require(
        source.point == point,
        "recovery point changed during selection",
    )?;
    restore_archive(client, source, plan_only, yes)
}

fn restore_archive(
    client: BorgClient,
    source: crate::recovery::RestoreSource,
    plan_only: bool,
    yes: bool,
) -> Result<()> {
    let point = &source.point;
    let retained = format!(
        "{}-r{}",
        point.manifest.instance.chars().take(30).collect::<String>(),
        stamp()?
    );
    let plan = build_plan(&config()?, &client, source, retained)?;
    drop(client);
    show(&plan)?;
    if plan_only {
        return Ok(());
    }
    confirm_changes("", "restore", yes)?;
    let temp = Temp::new()?;
    let path = temp.0.join("restore-plan.json");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    serde_json::to_writer(&mut file, &plan)?;
    file.sync_all()?;
    // The SSH fd-passing helper also checks the enrolled destination in the worker.
    let mut lock = supervisor()?;
    lock.envs(std::env::vars_os().filter(|(key, _)| recovery_variable(key)));
    if plan.current.is_some() {
        let since = stamp()?.to_string();
        progress("requesting a fresh verified backup of the current service before restore");
        execute(cmd("systemctl").args([
            "start",
            &format!(
                "backup-guests-service@{}.service",
                plan.point.manifest.instance
            ),
        ]))?;
        if let Some(current) = &plan.current {
            if current["type"] == "virtual-machine" && current["status"] == "Running" {
                let source = BackupSource::read(current)?;
                let (before, _, _) = image_spec(&config()?, "prod", &source.image)?;
                healthy("prod", &plan.point.manifest.instance, &before)?;
            }
        }
        lock.args(["--require-backup", &plan.point.manifest.instance, &since]);
    }
    lock.arg("--")
        .arg(std::env::current_exe()?)
        .arg("--restore-worker")
        .arg(&path);
    execute(&mut lock)?;
    progress("restored application passed health checks; requesting a fresh verified backup");
    execute(cmd("systemctl").args(["start", &format!("backup-guests-service@{}.service", plan.point.manifest.instance)]))
        .map_err(|e| format!("restore completed, but its post-restore backup failed: {e}; inspect backup journals before retrying"))?;
    // The mandatory backup stops and starts the guest again. Incus may
    // report Running before the VM agent or the service is ready.
    healthy("prod", &plan.point.manifest.instance, &plan.spec).map_err(|e| {
        format!("restore and backup completed but the service did not become healthy: {e}").into()
    })
}

fn recovery_variable(key: &std::ffi::OsStr) -> bool {
    key == "INCUS_BACKUP_BBR_HOST" || key.to_str().is_some_and(|s| s.starts_with("BORG_"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restore_worker_keeps_borg_and_the_bbr_pin_only() {
        assert!(recovery_variable("BORG_RSH".as_ref()));
        assert!(recovery_variable("INCUS_BACKUP_BBR_HOST".as_ref()));
        assert!(!recovery_variable(
            "INCUS_BACKUP_BBR_HOST_OVERRIDE".as_ref()
        ));
        assert!(!recovery_variable("SSH_AUTH_SOCK".as_ref()));
    }

    #[test]
    fn unified_catalog_orders_both_sources_and_separates_hosts() {
        let local = Point::Local {
            host: "here".into(),
            instance: "app".into(),
            record: Recovery {
                schema: 1,
                point: "pre-upgrade-2000000000".into(),
                project: "prod".into(),
                instance: "app".into(),
                source: BackupSource {
                    uuid: "uuid".into(),
                    generation: "generation".into(),
                    image: "a".repeat(64),
                    revision: "b".repeat(40),
                },
                volumes: spec().volumes,
                backup: Some("backup-guests-1-1".into()),
            },
            available: false,
            locations: vec!["fast/app-persist-retained-1".into()],
        };
        let archive = |host: &str, timestamp: u64| {
            Point::Archive(RecoveryPoint {
            archive:format!("{host}--prod--app--backup-guests-{timestamp}-1"), image_retained:true,
            manifest:serde_json::from_value(json!({"schema_version":2,"host":host,"project":"prod","instance":"app","instance_type":"container",
                "recovery_point":format!("backup-guests-{timestamp}-1"),"original_status":"Running","consistency":"clean-shutdown","root_included":false,"volumes":[],
                "recovery_metadata":{"capture_timestamp_unix":timestamp,"configuration_revision":"revision","root_image":"image","image_archive":"archive","image_properties":{},"ownership_mapping":{},"persistence_devices":{},"external_dependencies":{},"volume_properties":{}}})).unwrap() })
        };
        let mut points = [archive("there", 1), local, archive("here", 3)];
        points.sort_by_key(|p| std::cmp::Reverse(p.timestamp()));
        assert!(matches!(points[0], Point::Archive(_)));
        assert!(matches!(points[1], Point::Local { .. }));
        assert!(points[1].label().contains("detached"));
        assert!(points[1].label().contains("fast/app-persist-retained-1"));
        assert_eq!(points[0].service(), points[1].service());
        assert_ne!(points[0].service(), points[2].service());
        assert!(local_point(points[1].name()));
        assert!(!local_point(points[0].name()));
        assert!(!local_point("pre-upgrade-../other"));
    }
    fn spec() -> Spec {
        Spec {
            schema: 1,
            upgrade: Default::default(),
            upgrade_via: vec![],
            backup: None,
            instance_type: "container".into(),
            profile: "default".into(),
            root_size: "2GiB".into(),
            volumes: BTreeMap::from([(
                "persist".into(),
                Volume {
                    pool: "fast".into(),
                    size: "1GiB".into(),
                },
            )]),
            nesting: false,
            intel_render: false,
            scratch: None,
            media: None,
            cpu: "1".into(),
            memory: "256MiB".into(),
            health: vec![vec!["/bin/true".into()]],
        }
    }
    fn instance() -> Value {
        json!({"name":"app","type":"container","ephemeral":false,"status":"Running","expanded_config":{"security.privileged":"false","user.service.project":"prod","user.service.kind":"app"},"expanded_devices":{
        "root":{"type":"disk","pool":"fast","path":"/"},"persist":{"type":"disk","pool":"fast","path":"/persist","source":"app-persist"},"eth0":{"type":"nic","network":"incusbr0"}}})
    }
    #[test]
    fn restore_rejects_unknown_or_exposed_devices_and_wrong_volume_identity() {
        let valid = instance();
        assert!(ensure_safe_instance(&valid, "app", "app", &spec()).is_ok());
        for device in [
            json!({"type":"proxy","listen":"tcp:0.0.0.0:80"}),
            json!({"type":"disk","path":"/data","source":"/etc"}),
        ] {
            let mut value = valid.clone();
            value["expanded_devices"]["unexpected"] = device;
            assert!(ensure_safe_instance(&value, "app", "app", &spec()).is_err());
        }
        let mut value = valid;
        value["expanded_devices"]["persist"]["source"] = json!("other-persist");
        assert!(ensure_safe_instance(&value, "app", "app", &spec()).is_err());
    }
    #[test]
    fn restore_vm_requires_virtiofs_and_uses_same_storage_contract() {
        let mut definition = spec();
        definition.instance_type = "virtual-machine".into();
        let mut value = instance();
        value["type"] = json!("virtual-machine");
        assert!(ensure_safe_instance(&value, "app", "app", &definition).is_err());
        value["expanded_devices"]["persist"]["io.bus"] = json!("virtiofs");
        assert!(ensure_safe_instance(&value, "app", "app", &definition).is_ok());
    }
    #[test]
    fn image_rebuild_must_preserve_exact_source_provenance() {
        let record = ImageRecord {
            schema_version: 1,
            fingerprint: "a".repeat(64),
            instance_type: "container".into(),
            properties: BTreeMap::from([
                ("user.service.repository".into(), "owner/repo".into()),
                ("user.service.kind".into(), "app".into()),
                ("user.service.revision".into(), "b".repeat(40)),
            ]),
            files: vec![],
        };
        assert!(image_identity(&record, "owner/repo", "app", &"b".repeat(40), "container").is_ok());
        assert!(
            image_identity(&record, "owner/repo", "app", &"c".repeat(40), "container").is_err()
        );
        assert!(
            image_identity(&record, "owner/other", "app", &"b".repeat(40), "container").is_err()
        );
    }
    #[test]
    fn restore_applies_local_overrides_without_promoting_inherited_vm_keys() {
        let value = json!({"config":{"limits.cpu":"2","volatile.uuid":"old","image.os":"debian","user.service.revision":"old"},"expanded_config":{"limits.cpu":"2","security.secureboot":"false"}});
        assert_eq!(
            restore_config(&value).unwrap(),
            BTreeMap::from([("limits.cpu".into(), "2".into())])
        );
    }
    #[test]
    fn approval_ignores_restart_bookkeeping_but_checks_identity_and_settings() {
        let mut before = instance();
        before["config"] = json!({"volatile.uuid":"original","volatile.eth0.host_name":"veth-old","limits.cpu":"1"});
        let mut after = before.clone();
        after["config"]["volatile.eth0.host_name"] = json!("veth-new");
        assert_eq!(state(&before).unwrap(), state(&after).unwrap());
        after["config"]["limits.cpu"] = json!("2");
        assert_ne!(state(&before).unwrap(), state(&after).unwrap());
        after["config"]["limits.cpu"] = json!("1");
        after["config"]["volatile.uuid"] = json!("replacement");
        assert_ne!(state(&before).unwrap(), state(&after).unwrap());
    }
    #[test]
    fn zfs_paths_follow_pool_configuration_and_reject_traversal() {
        assert_eq!(
            dataset(
                &json!({"config":{"zfs.pool_name":"fast/incus"}}),
                "prod",
                "app-persist"
            )
            .unwrap(),
            "fast/incus/custom/prod_app-persist"
        );
        assert!(dataset(
            &json!({"config":{"source":"/dev/sda"}}),
            "prod",
            "app-persist"
        )
        .is_err());
        assert!(dataset(
            &json!({"config":{"source":"fast/../else"}}),
            "prod",
            "app-persist"
        )
        .is_err());
    }
}
