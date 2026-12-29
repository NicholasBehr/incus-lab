//! Removal is a normal lifecycle operation: one approval, fresh backup, then
//! locked identity revalidation and deletion through Incus (never zfs destroy).
use super::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Plan {
    pub source: BackupSource,
    project: String,
    name: String,
    instances: BTreeMap<String, BackupSource>,
    volumes: BTreeMap<String, OwnedVolume>,
    retained_data: Option<String>,
    root_snapshots: BTreeMap<String, Value>,
    evidence: Vec<PathBuf>,
}
#[derive(Clone, Debug, Serialize, PartialEq)]
struct OwnedVolume {
    pool: String,
    name: String,
    metadata: Value,
    dataset: String,
    guid: String,
    snapshots: BTreeMap<String, String>,
    clones: BTreeSet<String>,
}
fn zfs(property: &str, dataset: &str) -> Result<String> {
    Ok(String::from_utf8(output(
        cmd("zfs").args(["get", "-Hp", "-o", "value", property, dataset]),
    )?)?
    .trim()
    .into())
}
fn volume(project: &str, pool: &str, name: &str) -> Result<OwnedVolume> {
    let metadata = query(
        project,
        &format!("storage-pools/{pool}/volumes/custom/{name}"),
    )?;
    require(
        metadata["content_type"] == "filesystem"
            && metadata["config"]["zfs.block_mode"]
                .as_str()
                .unwrap_or("false")
                == "false",
        "removal requires filesystem volumes",
    )?;
    let dataset = storage::dataset(project, pool, name)?;
    let listing = String::from_utf8(output(
        cmd("zfs").args(["list", "-H", "-t", "snapshot", "-o", "name", "-r", &dataset]),
    )?)?;
    let mut snapshots = BTreeMap::new();
    let mut clones = BTreeSet::new();
    for snapshot in listing.lines() {
        require(
            snapshot.starts_with(&format!("{dataset}@")),
            "unexpected nested dataset in removal",
        )?;
        require(
            zfs("userrefs", snapshot)? == "0" && zfs("defer_destroy", snapshot)? == "off",
            "held or deferred snapshot blocks removal",
        )?;
        snapshots.insert(snapshot.into(), zfs("guid", snapshot)?);
        let dependencies = zfs("clones", snapshot)?;
        if dependencies != "-" {
            clones.extend(dependencies.split(',').map(str::to_owned));
        }
    }
    Ok(OwnedVolume {
        pool: pool.into(),
        name: name.into(),
        metadata,
        guid: zfs("guid", &dataset)?,
        dataset,
        snapshots,
        clones,
    })
}
impl Plan {
    pub fn token(&self) -> Result<String> {
        let mut process = cmd("sha256sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        process
            .stdin
            .take()
            .ok_or("missing approval input")?
            .write_all(&serde_json::to_vec(self)?)?;
        let result = process.wait_with_output()?;
        require(result.status.success(), "removal approval checksum failed")?;
        let digest = String::from_utf8(result.stdout)?
            .split_whitespace()
            .next()
            .ok_or("missing approval checksum")?
            .to_owned();
        require(hex(&digest, &[64]), "invalid removal approval checksum")?;
        Ok(digest)
    }
    fn approved_token(&self) -> Result<String> {
        if self.project != "prod" || !Path::new("/etc/backup-guests-instances.json").try_exists()? {
            return self.token();
        }
        let point = std::env::var("INCUS_BACKUP_RECOVERY_POINT")?;
        let record = backup_guests::rolling::read(&self.name, &point)?;
        require(
            record.recovery.source == self.source && record.journal.original_status == "Stopped",
            "final snapshot belongs to another deployment",
        )?;
        record.check()?;
        // Reconstruct exactly the approved inventory. Only the supervisor's
        // fresh, committed snapshot GUIDs can be absent from that preview.
        // The full plan still guards every deletion, including these snapshots.
        let mut approved = self.clone();
        for item in &record.manifest.volumes {
            let owned = approved
                .volumes
                .get_mut(&item.dataset)
                .ok_or("final dataset changed")?;
            let key = format!("{}@snapshot-{point}", item.dataset);
            require(
                owned.name == item.source
                    && owned.pool == item.pool
                    && owned.snapshots.remove(&key).as_ref() == Some(&item.snapshot_guid),
                "final snapshot identity changed",
            )?;
        }
        approved.token()
    }

    pub fn summary(&self) -> String {
        let mut text = format!(
            "Remove {}/{} and its service-owned local recovery history:\n",
            self.project, self.name
        );
        for name in self.instances.keys() {
            let snapshots = self.root_snapshots[name].as_array().map_or(0, Vec::len);
            text.push_str(&format!(
                "  instance: {name} ({snapshots} disposable root snapshots)\n"
            ));
        }
        if let Some(data) = &self.retained_data {
            text.push_str(&format!("  retain {data} (unbacked, needed for restore)\n"));
        }
        for volume in self.volumes.values() {
            text.push_str(&format!(
                "  volume: {}/{} ({} snapshots)\n",
                volume.pool,
                volume.name,
                volume.snapshots.len()
            ));
        }
        if self.project == "prod" {
            text.push_str("A fresh verified off-host backup of the current service and its exact build image is required before deletion.\n");
        } else {
            text.push_str("Disposable test resources have no production off-host backup.\n");
        }
        text.push_str("Retained local writes/history will be deleted. Borg archives, shared images, external storage and recovery journals remain.\n");
        text
    }
    fn order(&self) -> Result<Vec<String>> {
        let mut remaining: BTreeSet<_> = self.volumes.keys().cloned().collect();
        let mut order = Vec::new();
        while !remaining.is_empty() {
            let next = remaining
                .iter()
                .find(|key| {
                    !self.volumes[*key]
                        .clones
                        .iter()
                        .any(|clone| remaining.contains(clone))
                })
                .cloned()
                .ok_or("cyclic ZFS clone dependency blocks removal")?;
            remaining.remove(&next);
            order.push(next);
        }
        Ok(order)
    }
}

pub fn plan(config: &Config, project: &str, name: &str) -> Result<Plan> {
    let current = query(project, &format!("instances/{name}"))?;
    let source = BackupSource::read(&current)?;
    let image = query(project, &format!("images/{}", source.image))?;
    require(
        image["fingerprint"] == source.image
            && image["type"] == current["type"]
            && image["cached"] == false
            && image["auto_update"] == false
            && image["expires_at"] == "0001-01-01T00:00:00Z"
            && image["properties"]["user.service.repository"] == config.repository,
        "removal requires the exact retained service image and its provenance",
    )?;
    let kind = image["properties"]["user.service.kind"]
        .as_str()
        .ok_or("missing service kind")?;
    let revision = image["properties"]["user.service.revision"]
        .as_str()
        .ok_or("missing source revision")?;
    let spec = recovery_spec(config, kind, revision)?;
    let settings = current["expanded_config"]
        .as_object()
        .ok_or("missing expanded instance configuration")?;
    require(
        !settings.keys().any(|key| {
            key.starts_with("raw.")
                || key.starts_with("linux.kernel_modules")
                || key.starts_with("security.syscalls")
        }) && current["expanded_config"]["snapshots.schedule"]
            .as_str()
            .unwrap_or("")
            .is_empty()
            && current["expanded_config"]["security.privileged"]
                .as_str()
                .unwrap_or("false")
                == "false",
        "unexpected low-level service configuration blocks removal",
    )?;
    // Shared recovery validation handles both containers and VirtioFS VMs.
    validate_devices(&current, name, &spec)?;
    require(
        current["name"] == name
            && current["ephemeral"] == false
            && current["type"] == spec.instance_type
            && current["expanded_config"]["user.service.project"] == project
            && current["expanded_config"]["user.service.kind"] == kind
            && source.revision == revision
            && matches!(current["status"].as_str(), Some("Running" | "Stopped")),
        "removal target violates service identity",
    )?;
    let layout = storage::read_protected(project, name, &current)?;
    let mut plan = Plan {
        source: source.clone(),
        project: project.into(),
        name: name.into(),
        instances: BTreeMap::from([(name.into(), source)]),
        volumes: BTreeMap::new(),
        retained_data: spec
            .unbacked_data
            .then(|| format!("{}/{name}-data", spec.volumes["data"].pool)),
        root_snapshots: BTreeMap::new(),
        evidence: Vec::new(),
    };
    for (role, layout) in layout {
        let owned = volume(project, &layout.pool, &format!("{name}-{role}"))?;
        plan.volumes.insert(owned.dataset.clone(), owned);
    }
    let mut attached_retained = BTreeSet::new();
    // Lifecycle snapshot metadata proves ownership of unattached retained copies.
    for snapshot in backup_guests::local::snapshots(project, None)? {
        if snapshot.instance != name
            || plan.retained_data.as_deref()
                == Some(&format!(
                    "{}/{}",
                    snapshot.intent.pool, snapshot.intent.volume
                ))
        {
            continue;
        }
        if !plan
            .volumes
            .values()
            .any(|v| v.pool == snapshot.intent.pool && v.name == snapshot.intent.volume)
        {
            let owned = volume(project, &snapshot.intent.pool, &snapshot.intent.volume)?;
            if owned.metadata["used_by"] == json!([]) {
                plan.volumes.insert(owned.dataset.clone(), owned);
            } else {
                attached_retained.insert(owned.dataset);
            }
        }
    }
    let records = Path::new("/var/lib/incus-backup/restores");
    if records.exists() && project == "prod" {
        let info = fs::symlink_metadata(records)?;
        require(
            info.is_dir() && info.uid() == 0 && info.permissions().mode() & 0o077 == 0,
            "unsafe recovery evidence directory",
        )?;
        for entry in fs::read_dir(records)? {
            let path = entry?.path();
            let info = fs::symlink_metadata(&path)?;
            require(
                info.is_file() && info.uid() == 0 && info.permissions().mode() & 0o077 == 0,
                "unsafe recovery evidence",
            )?;
            let record: Value = serde_json::from_slice(&fs::read(&path)?)?;
            if record["service"] != name {
                continue;
            }
            let retained = record["retained_instance"]
                .as_str()
                .filter(|v| super::name(v))
                .ok_or("invalid retained instance evidence")?;
            require(
                path.file_name()
                    .is_some_and(|v| v == format!("restore-{retained}.json").as_str()),
                "recovery evidence filename mismatch",
            )?;
            let instances = query(project, "instances?recursion=1")?;
            let original = instances
                .as_array()
                .ok_or("invalid instance inventory")?
                .iter()
                .find(|i| i["name"] == retained);
            if let Some(original) = original {
                require(
                    original["status"] == "Stopped"
                        && original["ephemeral"] == false
                        && original["expanded_config"]["boot.autostart"] == "false"
                        && original["config"]["user.service.restore-retained"] == record["archive"]
                        && original["expanded_devices"].as_object().is_some_and(|d| {
                            d.values()
                                .all(|v| matches!(v["type"].as_str(), Some("disk" | "none")))
                        }),
                    "retained instance is not stopped and network-fenced",
                )?;
                plan.instances
                    .insert(retained.into(), BackupSource::read(original)?);
            }
            for v in record["volumes"]
                .as_array()
                .ok_or("missing retained volume evidence")?
            {
                let role = v["mount"]
                    .as_str()
                    .and_then(|s| s.strip_prefix('/'))
                    .filter(|s| matches!(*s, "persist" | "persist-data" | "data"))
                    .ok_or("invalid retained role")?;
                let pool = v["pool"]
                    .as_str()
                    .filter(|s| matches!(*s, "fast" | "bulk"))
                    .ok_or("invalid retained pool")?;
                let saved = format!("{retained}-{role}");
                let inventory = query(
                    project,
                    &format!("storage-pools/{pool}/volumes/custom?recursion=1"),
                )?;
                if !inventory
                    .as_array()
                    .is_some_and(|all| all.iter().any(|volume| volume["name"] == saved))
                {
                    require(
                        original.is_none(),
                        "retained instance is missing an owned volume",
                    )?;
                    continue;
                }
                let owned = volume(project, pool, &saved)?;
                if let Some(original) = original {
                    require(
                        original["expanded_devices"][role]["source"] == owned.name
                            && original["expanded_devices"][role]["pool"] == pool
                            && owned.metadata["used_by"]
                                == json!([format!("/1.0/instances/{retained}?project={project}")]),
                        "retained instance volume ownership mismatch",
                    )?;
                } else {
                    require(
                        owned.metadata["used_by"] == json!([]),
                        "orphaned retained volume is attached to another owner",
                    )?;
                }
                plan.volumes.insert(owned.dataset.clone(), owned);
            }
            plan.evidence.push(path);
        }
    }
    require(
        attached_retained
            .iter()
            .all(|key| plan.volumes.contains_key(key)),
        "retained volume is attached without matching recovery evidence",
    )?;
    for owned in plan.volumes.values() {
        require(
            owned
                .clones
                .iter()
                .all(|clone| plan.volumes.contains_key(clone)),
            "a service snapshot has clones outside the removal set; inspect dependencies first",
        )?;
    }
    plan.order()?;
    for instance in plan.instances.keys() {
        let snapshots = query(
            project,
            &format!("instances/{instance}/snapshots?recursion=1"),
        )?;
        require(snapshots.is_array(), "invalid instance snapshot inventory")?;
        plan.root_snapshots.insert(instance.clone(), snapshots);
    }
    plan.evidence.sort();
    Ok(plan)
}

pub fn apply(
    config: &Config,
    project: &str,
    name: &str,
    approval: Option<&str>,
    backup_source: Option<&BackupSource>,
) -> Result<()> {
    let plan = plan(config, project, name)?;
    require(
        approval == Some(plan.approved_token()?.as_str()),
        "removal inventory changed after approval; inspect and retry",
    )?;
    if project == "prod" {
        require(
            backup_source == Some(&plan.source),
            "service identity changed while backing up",
        )?;
        require(
            std::env::var("INCUS_BACKUP_RECOVERY_POINT")
                .is_ok_and(|v| v.starts_with("backup-guests-")),
            "fresh verified backup receipt is missing",
        )?;
    }
    record_resource(
        &ResourceChange {
            resource: "remove".into(),
            before: serde_json::to_string(&plan)?,
            after: "absent".into(),
        },
        "intent",
    )?;
    // Never force shutdown. A stop refusal preserves the guest and all data.
    if query(project, &format!("instances/{name}"))?["status"] == "Running" {
        execute(incus(project).args(["stop", name, "--timeout", "120"]))?;
    }
    for instance in plan.instances.keys() {
        require(
            query(project, &format!("instances/{instance}"))?["status"] == "Stopped",
            "refusing to delete a running instance",
        )?;
        require(
            BackupSource::read(&query(project, &format!("instances/{instance}"))?)?
                == plan.instances[instance]
                && query(
                    project,
                    &format!("instances/{instance}/snapshots?recursion=1"),
                )? == plan.root_snapshots[instance],
            "instance identity or root snapshots changed during removal",
        )?;
        execute(incus(project).args(["delete", instance]))?;
    }
    for key in plan.order()? {
        let owned = &plan.volumes[&key];
        let latest = volume(project, &owned.pool, &owned.name)?;
        require(
            latest.guid == owned.guid
                && latest.snapshots == owned.snapshots
                && latest.metadata["used_by"] == json!([])
                && latest.clones.is_empty(),
            "volume identity, snapshots or attachment changed during removal",
        )?;
        execute(incus(project).args(["storage", "volume", "delete", &owned.pool, &owned.name]))?;
    }
    // Prove absence before removing evidence. Keep backup journals for recovery/audit.
    let instances = query(project, "instances?recursion=1")?;
    require(
        instances.as_array().is_some_and(|all| {
            all.iter().all(|i| {
                !plan
                    .instances
                    .contains_key(i["name"].as_str().unwrap_or(""))
            })
        }),
        "removed instance remains",
    )?;
    for pool in plan
        .volumes
        .values()
        .map(|v| v.pool.as_str())
        .collect::<BTreeSet<_>>()
    {
        let volumes = query(
            project,
            &format!("storage-pools/{pool}/volumes/custom?recursion=1"),
        )?;
        require(
            volumes.as_array().is_some_and(|all| {
                all.iter().all(|v| {
                    !plan
                        .volumes
                        .values()
                        .any(|owned| owned.pool == pool && v["name"] == owned.name)
                })
            }),
            "removed volume remains",
        )?;
    }
    for path in &plan.evidence {
        fs::remove_file(path)?;
        File::open(path.parent().unwrap())?.sync_all()?;
    }
    record_resource(
        &ResourceChange {
            resource: "remove".into(),
            before: format!("{project}/{name}"),
            after: "absent".into(),
        },
        "verified",
    )?;
    println!("Removed {project}/{name}, its owned volumes and identified local history. Off-host recovery points and shared images remain.");
    Ok(())
}
