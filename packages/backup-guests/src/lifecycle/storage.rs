use super::*;
use std::io::Write;

pub use crate::local::{Recovery, Volume};

pub fn bytes(value: &str) -> Result<u64> {
    let end = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let number = value[..end].parse::<u64>()?;
    let factor = match &value[end..] {
        "" | "B" => 1,
        "kB" | "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return Err(
            "storage size must be a positive integer with B/KB/MB/GB/TB or KiB/MiB/GiB/TiB units"
                .into(),
        ),
    };
    number
        .checked_mul(factor)
        .filter(|n| *n > 0)
        .ok_or_else(|| "invalid or overflowing storage size".into())
}

pub fn validate_layout(volumes: &BTreeMap<String, Volume>) -> Result<()> {
    require(
        volumes.contains_key("persist"),
        "volumes must declare persist",
    )?;
    for (role, volume) in volumes {
        require(
            (role == "persist" && volume.pool == "fast")
                || (role == "persist-data" && matches!(volume.pool.as_str(), "fast" | "bulk")),
            "only persist on fast and optional persist-data on fast/bulk are supported",
        )?;
        bytes(&volume.size)?;
    }
    Ok(())
}

pub fn pools(project: &str, volumes: &BTreeMap<String, Volume>) -> Result<()> {
    for pool in volumes.values().map(|v| &v.pool).collect::<BTreeSet<_>>() {
        require(
            query(project, &format!("storage-pools/{pool}"))?["driver"] == "zfs",
            "persistence pools must use ZFS",
        )?;
    }
    Ok(())
}

pub fn absent(project: &str, pool: &str, name: &str) -> Result<()> {
    let volumes = query(
        project,
        &format!("storage-pools/{pool}/volumes/custom?recursion=1"),
    )?;
    require(
        !volumes
            .as_array()
            .ok_or("invalid volume list")?
            .iter()
            .any(|v| v["name"] == name),
        "destination volume already exists; inspect retained resources",
    )
}

pub fn read(project: &str, name: &str, instance: &Value) -> Result<BTreeMap<String, Volume>> {
    let mut result = BTreeMap::new();
    for role in ["persist", "persist-data"] {
        let device = &instance["expanded_devices"][role];
        if device.is_null() {
            continue;
        }
        let pool = device["pool"].as_str().ok_or("volume has no pool")?;
        let volume = query(
            project,
            &format!("storage-pools/{pool}/volumes/custom/{name}-{role}"),
        )?;
        require(
            volume["content_type"] == "filesystem"
                && volume["config"]["zfs.block_mode"]
                    .as_str()
                    .unwrap_or("false")
                    == "false"
                && volume["config"]["zfs.use_refquota"]
                    .as_str()
                    .unwrap_or("false")
                    == "false"
                && volume["used_by"] == json!([format!("/1.0/instances/{name}?project={project}")]),
            "persistence must be an exclusive ZFS filesystem with a quota covering snapshots",
        )?;
        let dataset = dataset(project, pool, &format!("{name}-{role}"))?;
        let reservations = String::from_utf8(output(cmd("zfs").args([
            "get",
            "-Hp",
            "-o",
            "value",
            "reservation,refreservation",
            &dataset,
        ]))?)?;
        require(
            reservations.lines().count() == 2 && reservations.lines().all(|v| v == "0"),
            "service filesystem quotas must not reserve space",
        )?;
        let size = volume["config"]["size"]
            .as_str()
            .ok_or("persistence volume must have an explicit quota")?;
        result.insert(
            role.into(),
            Volume {
                pool: pool.into(),
                size: bytes(size)?.to_string(),
            },
        );
    }
    validate_layout(&result)?;
    pools(project, &result)?;
    Ok(result)
}

#[derive(Debug, Serialize)]
pub struct StoragePlan {
    pub operation: String,
    pub project: String,
    pub instance: String,
    pub source: BackupSource,
    pub target_image: String,
    pub from: BTreeMap<String, Volume>,
    pub to: BTreeMap<String, Volume>,
    pub recovery_point: Option<String>,
    pub recovery: Option<Recovery>,
    pub resources: Option<ResourcePlan>,
}

#[derive(Debug, Serialize)]
struct Capacity {
    total_bytes: u64,
    used_bytes: u64,
    available_bytes: u64,
    required_free_bytes: u64,
}

fn display_bytes(value: u64) -> String {
    format!(
        "{:.2} GiB ({value} bytes)",
        value as f64 / (1u64 << 30) as f64
    )
}

fn capacity(project: &str, required: BTreeMap<String, u64>) -> Result<BTreeMap<String, Capacity>> {
    required
        .into_iter()
        .map(|(pool, required_free_bytes)| {
            let resources = query(project, &format!("storage-pools/{pool}/resources"))?;
            let total_bytes = resources["space"]["total"]
                .as_u64()
                .ok_or("pool capacity unavailable")?;
            let used_bytes = resources["space"]["used"]
                .as_u64()
                .ok_or("pool usage unavailable")?;
            let available_bytes = total_bytes
                .checked_sub(used_bytes)
                .ok_or("invalid pool accounting")?;
            Ok((
                pool,
                Capacity {
                    total_bytes,
                    used_bytes,
                    available_bytes,
                    required_free_bytes,
                },
            ))
        })
        .collect()
}

fn check_capacity(capacity: BTreeMap<String, Capacity>) -> Result<()> {
    for (pool, capacity) in capacity {
        require(capacity.available_bytes >= capacity.required_free_bytes,
            &format!("insufficient free space on {pool}: {} available, {} required including safety headroom", capacity.available_bytes, capacity.required_free_bytes))?;
    }
    Ok(())
}

// These are filesystem volumes: quotas are limits, not allocated copies.
const MIN_HEADROOM: u64 = 64 * 1024 * 1024;

fn trial_free(total: u64, delta: u64) -> Result<u64> {
    require(total > 0, "unknown pool size")?;
    total
        .div_ceil(5)
        .checked_add(delta)
        .ok_or_else(|| "trial space overflow".into())
}

// An admission threshold, not a reservation. Allow 5% of live logical
// data to diverge per step, with a 64 MiB minimum per volume.
#[derive(Default)]
pub(super) struct TrialSpace(BTreeMap<String, u64>);
impl TrialSpace {
    pub(super) fn add(
        &mut self,
        name: &str,
        volumes: &BTreeMap<String, Volume>,
        steps: usize,
    ) -> Result<()> {
        for (role, vol) in volumes {
            let ds = dataset("prod", &vol.pool, &format!("{name}-{role}"))?;
            let live = crate::local::zfs("logicalreferenced", &ds)?.parse::<u64>()?;
            let delta = live
                .div_ceil(20)
                .max(MIN_HEADROOM)
                .checked_mul(steps.try_into()?)
                .ok_or("trial space overflow")?;
            let pool = self.0.entry(vol.pool.clone()).or_default();
            *pool = pool.checked_add(delta).ok_or("trial space overflow")?;
        }
        Ok(())
    }
    fn estimate(self) -> Result<BTreeMap<String, Capacity>> {
        let mut pools = capacity("prod", self.0)?;
        for space in pools.values_mut() {
            space.required_free_bytes = trial_free(space.total_bytes, space.required_free_bytes)?;
        }
        Ok(pools)
    }
    pub(super) fn check(self) -> Result<()> {
        check_capacity(self.estimate()?)
    }
}

pub fn dataset(project: &str, pool: &str, name: &str) -> Result<String> {
    let info = query(project, &format!("storage-pools/{pool}"))?;
    let base = info["config"]["zfs.pool_name"]
        .as_str()
        .or_else(|| info["config"]["source"].as_str())
        .ok_or("missing ZFS pool dataset")?;
    require(
        !base.is_empty()
            && base.split('/').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            }),
        "invalid ZFS pool dataset",
    )?;
    let dataset = format!("{base}/custom/{project}_{name}");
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
        "Incus volume has no matching ZFS filesystem",
    )?;
    Ok(dataset)
}

pub fn check_create(project: &str, spec: &Spec) -> Result<()> {
    super::quota::fresh(project, spec)?;
    let required = spec
        .volumes
        .values()
        .map(|v| (v.pool.clone(), MIN_HEADROOM))
        .collect();
    check_capacity(capacity(project, required)?)
}

pub(super) fn require_clone(project: &str, pool: &str) -> Result<()> {
    let pool = query(project, &format!("storage-pools/{pool}"))?;
    require(
        pool["config"]["zfs.clone_copy"].as_str().unwrap_or("true") == "true",
        "same-pool recovery requires native ZFS clone copies",
    )
}

impl StoragePlan {
    fn required_space(&self) -> Result<BTreeMap<String, u64>> {
        let mut required = BTreeMap::<String, u64>::new();
        for (role, to) in &self.to {
            let from = &self.from[role];
            let needed = if from.pool != to.pool {
                // Uncompressed logical allocation, including retained snapshots,
                // avoids assuming the destination has the source compression ratio.
                let dataset = dataset(
                    &self.project,
                    &from.pool,
                    &format!("{}-{role}", self.instance),
                )?;
                String::from_utf8(output(cmd("zfs").args([
                    "get",
                    "-Hp",
                    "-o",
                    "value",
                    "logicalused",
                    &dataset,
                ]))?)?
                .trim()
                .parse::<u64>()?
            } else {
                if self.operation == "rollback" {
                    require_clone(&self.project, &to.pool)?;
                }
                0 // In-place quota changes and ZFS clones allocate no full copy.
            };
            let value = required.entry(to.pool.clone()).or_default();
            *value = value
                .checked_add(needed)
                .ok_or("capacity budget overflow")?;
            required.entry(from.pool.clone()).or_default();
        }
        if let Some(resources) = &self.resources {
            for change in &resources.changes {
                if change.resource == "root" {
                    let growth = bytes(&change.after)?
                        .checked_sub(bytes(&change.before)?)
                        .ok_or("root shrink refused")?;
                    let value = required.entry("fast".into()).or_default();
                    *value = value
                        .checked_add(growth)
                        .ok_or("capacity budget overflow")?;
                }
            }
        }
        for value in required.values_mut() {
            *value = value
                .checked_add(MIN_HEADROOM)
                .ok_or("capacity budget overflow")?;
        }
        Ok(required)
    }

    fn capacity(&self) -> Result<BTreeMap<String, Capacity>> {
        if self.project == "prod" && self.operation == "upgrade" && !self.changed() {
            let mut space = TrialSpace::default();
            space.add(&self.instance, &self.from, 1)?;
            return space.estimate();
        }
        capacity(&self.project, self.required_space()?)
    }

    pub fn new(
        operation: &str,
        project: &str,
        name: &str,
        instance: &Value,
        fingerprint: &str,
        volumes: &BTreeMap<String, Volume>,
    ) -> Result<Self> {
        let from = read(project, name, instance)?;
        let to = volumes
            .iter()
            .map(|(role, volume)| {
                Ok((
                    role.clone(),
                    Volume {
                        pool: volume.pool.clone(),
                        size: bytes(&volume.size)?.to_string(),
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        require(
            from.keys().eq(to.keys()),
            "adding or removing persistence roles requires a separate explicit data migration",
        )?;
        pools(project, &to)?;
        Ok(Self {
            operation: operation.into(),
            project: project.into(),
            instance: name.into(),
            source: BackupSource::read(instance)?,
            target_image: fingerprint.into(),
            from,
            to,
            recovery_point: None,
            recovery: None,
            resources: None,
        })
    }

    pub fn changed(&self) -> bool {
        self.from != self.to
    }

    pub fn confirmation_summary(&self) -> Result<String> {
        self.summary_with_capacity(&self.capacity()?)
    }

    fn summary_with_capacity(&self, capacity: &BTreeMap<String, Capacity>) -> Result<String> {
        let mut summary = format!(
            "Deployment changes for {}/{}:\n",
            self.project, self.instance
        );
        if self.operation == "rollback" {
            summary.push_str(&format!(
                "  Recovery point: {}\n  Root image: {} -> {}\n  DATA-LOSS WARNING: active data will revert to this recovery point. Newer writes remain in retained volumes and require explicit recovery.\n",
                self.recovery_point.as_deref().ok_or("rollback recovery point missing")?,
                self.source.image, self.target_image,
            ));
        }
        if let Some(resources) = &self.resources {
            for change in &resources.changes {
                summary.push_str(&format!(
                    "  {}: {} -> {}\n",
                    change.resource,
                    if change.before.is_empty() {
                        "unlimited"
                    } else {
                        &change.before
                    },
                    change.after
                ));
            }
        }
        for (role, to) in &self.to {
            let from = &self.from[role];
            if from != to || self.operation == "rollback" {
                summary.push_str(&format!(
                    "  /{role}: {} / {} -> {} / {}\n",
                    from.pool,
                    display_bytes(bytes(&from.size)?),
                    to.pool,
                    display_bytes(bytes(&to.size)?)
                ));
                if self.operation == "rollback" || from.pool != to.pool {
                    summary.push_str(&format!("    Keep current volume as {}-{role}-retained-OPERATION_ID until verification and explicit cleanup.\n", crate::local::retention_prefix(&self.instance)));
                } else {
                    summary.push_str("    Resize quota in place; no duplicate volume.\n");
                }
            }
        }
        if self.operation == "upgrade"
            && !self.changed()
            && self.resources.as_ref().is_none_or(|r| r.changes.is_empty())
        {
            summary.push_str("  Resources and persistent volumes unchanged\n");
            for (pool, space) in capacity {
                summary.push_str(&format!(
                    "  {pool}   {:.2} GiB available · {:.2} GiB required (rechecked under lock)\n",
                    space.available_bytes as f64 / (1u64 << 30) as f64,
                    space.required_free_bytes as f64 / (1u64 << 30) as f64
                ));
            }
            return Ok(summary);
        }
        summary.push_str("Pool capacity (estimates; rechecked under the lifecycle lock):\n");
        for (pool, space) in capacity {
            summary.push_str(&format!(
                "  {pool}: available {}; total {}; used {}; required free {}\n",
                display_bytes(space.available_bytes),
                display_bytes(space.total_bytes),
                display_bytes(space.used_bytes),
                display_bytes(space.required_free_bytes)
            ));
        }
        Ok(summary)
    }

    pub fn token(&self) -> Result<String> {
        let mut child = cmd("sha256sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("missing hash input")?
            .write_all(&serde_json::to_vec(self)?)?;
        let out = child.wait_with_output()?;
        require(out.status.success(), "approval checksum failed")?;
        let text = String::from_utf8(out.stdout)?;
        let hash = text
            .split_whitespace()
            .next()
            .ok_or("missing approval checksum")?;
        require(hex(hash, &[64]), "invalid approval checksum")?;
        Ok(hash.into())
    }

    pub fn approve(&self, approval: Option<&str>) -> Result<()> {
        self.verify_approval(approval)?;
        self.check()
    }

    fn verify_approval(&self, approval: Option<&str>) -> Result<()> {
        require(approval.is_some_and(|token| self.token().is_ok_and(|expected| expected == token)), "approved deployment plan or instance identity changed; inspect and retry the operation")?;
        Ok(())
    }

    pub fn check(&self) -> Result<()> {
        check_capacity(self.capacity()?)?;
        if self.operation != "rollback" {
            for (role, to) in &self.to {
                if bytes(&to.size)? < bytes(&self.from[role].size)? {
                    let dataset = dataset(
                        &self.project,
                        &self.from[role].pool,
                        &format!("{}-{role}", self.instance),
                    )?;
                    let used = String::from_utf8(output(
                        cmd("zfs").args(["get", "-Hp", "-o", "value", "used", &dataset]),
                    )?)?
                    .trim()
                    .parse::<u64>()?;
                    require(
                        bytes(&to.size)? >= used,
                        "requested quota is below current allocation including snapshots",
                    )?;
                }
            }
        }
        // Positively check destination absence before stopping the service.
        for (role, to) in &self.to {
            if self.from[role].pool != to.pool {
                absent(
                    &self.project,
                    &to.pool,
                    &format!("{}-{role}", self.instance),
                )?;
            }
        }
        Ok(())
    }

    pub fn apply(&self, retention: &str, point: &str) -> Result<()> {
        for (role, to) in &self.to {
            let from = &self.from[role];
            let name = format!("{}-{role}", self.instance);
            if from.pool != to.pool {
                // Copy all snapshots, then switch the stopped guest. Keep the
                // source so a failed copy/switch never destroys a recovery set.
                execute(incus(&self.project).args([
                    "storage",
                    "volume",
                    "copy",
                    &format!("{}/{name}", from.pool),
                    &format!("{}/{name}", to.pool),
                ]))?;
                verify_replica(&self.project, &from.pool, &to.pool, &name, point)?;
                execute(incus(&self.project).args([
                    "config",
                    "device",
                    "set",
                    &self.instance,
                    role,
                    &format!("pool={}", to.pool),
                ]))?;
                execute(incus(&self.project).args([
                    "storage",
                    "volume",
                    "rename",
                    &from.pool,
                    &name,
                    &format!(
                        "{}-{role}-retained-{retention}",
                        crate::local::retention_prefix(&self.instance)
                    ),
                ]))?;
            }
            if from.size != to.size {
                execute(incus(&self.project).args([
                    "storage",
                    "volume",
                    "set",
                    &to.pool,
                    &name,
                    &format!("size={}", to.size),
                ]))?;
            }
        }
        Ok(())
    }
}

pub fn snapshot(project: &str, name: &str, point: &str, recovery: &Recovery) -> Result<Recovery> {
    for (role, volume) in &recovery.volumes {
        execute(incus(project).args([
            "storage",
            "volume",
            "snapshot",
            "create",
            "--no-expiry",
            &volume.pool,
            &format!("{name}-{role}"),
            point,
        ]))?;
    }
    let description = serde_json::to_string(&recovery)?;
    for (role, volume) in &recovery.volumes {
        let path = format!(
            "storage-pools/{}/volumes/custom/{name}-{role}/snapshots/{point}",
            volume.pool
        );
        let snapshot = query(project, &path)?;
        execute(cmd("incus").args(["--force-local", "query", "--request", "PUT", "--wait", &format!("/1.0/{path}?project={project}"), "--data", &json!({"description": description, "expires_at": "0001-01-01T00:00:00Z", "config": snapshot["config"]}).to_string()]))?;
        let snapshot = query(project, &path)?;
        require(
            snapshot["description"] == description
                && snapshot["expires_at"] == "0001-01-01T00:00:00Z",
            "recovery snapshot pairing or retention could not be verified",
        )?;
    }
    Ok(recovery.clone())
}

// Incus transfers ZFS snapshots with native stream checksums. Snapshot GUIDs
// survive replication; zfs diff checks that the copied head has no changes
// beyond the final quiesced recovery snapshot before switching attachments.
fn verify_replica(project: &str, from: &str, to: &str, name: &str, point: &str) -> Result<()> {
    let source = dataset(project, from, name)?;
    let destination = dataset(project, to, name)?;
    let source_snapshot = format!("{source}@snapshot-{point}");
    let destination_snapshot = format!("{destination}@snapshot-{point}");
    let guid = |snapshot: &str| -> Result<Vec<u8>> {
        output(cmd("zfs").args(["get", "-H", "-o", "value", "guid", snapshot]))
    };
    require(
        guid(&source_snapshot)? == guid(&destination_snapshot)?,
        "copied recovery snapshot has a different ZFS identity",
    )?;
    check_head(&destination, &destination_snapshot)
}

pub(super) fn check_head(destination: &str, destination_snapshot: &str) -> Result<()> {
    // zfs diff needs a mounted filesystem. The destination is unattached and
    // the guest is stopped; mount it read-only solely for this native check.
    let temporary = Temp::new()?;
    let mountpoint = temporary.0.join("replica");
    fs::create_dir(&mountpoint)?;
    execute(
        cmd("mount")
            .args(["-t", "zfs", "-o", "ro,nosuid,nodev,noexec"])
            .arg(destination)
            .arg(&mountpoint),
    )?;
    struct Mount(Option<PathBuf>);
    impl Drop for Mount {
        fn drop(&mut self) {
            if let Some(path) = &self.0 {
                let _ = cmd("umount").arg(path).status();
            }
        }
    }
    let mut mount = Mount(Some(mountpoint.clone()));
    let verification = output(cmd("zfs").args(["diff", "-H", destination_snapshot, destination]))
        .and_then(|diff| {
            require(
                diff.is_empty(),
                "volume differs from its quiesced snapshot; service remains stopped",
            )
        });
    // Cutover must wait for successful cleanup on both verification paths.
    execute(cmd("umount").arg(&mountpoint))?;
    mount.0 = None;
    verification
}

// After an isolated upgrade the installed volume is a clone. Follow only
// exact, role-specific trial origins, including intermediate upgrade steps.
pub(crate) fn find_trial_ancestor(
    mut dataset: String,
    prefix: &str,
    mut matches: impl FnMut(&str) -> Result<bool>,
    origin: impl Fn(&str) -> Result<String>,
) -> Result<bool> {
    let mut seen = BTreeSet::new();
    loop {
        let value = origin(&dataset)?;
        if value == "-" {
            return Ok(false);
        }
        let (parent, id) = value
            .rsplit_once("@snapshot-pre-upgrade-")
            .ok_or("retained snapshot is not an ancestor of this volume")?;
        require(
            !id.is_empty()
                && id.len() <= 20
                && id.bytes().all(|c| c.is_ascii_digit())
                && parent == format!("{prefix}{id}")
                && seen.insert(id.to_owned()),
            "invalid pre-upgrade clone lineage",
        )?;
        if matches(id)? {
            return Ok(true);
        }
        dataset = parent.to_owned();
    }
}

fn trial_ancestor(
    dataset: String,
    prefix: &str,
    stamp: &str,
    origin: impl Fn(&str) -> Result<String>,
) -> Result<()> {
    require(
        find_trial_ancestor(dataset, prefix, |id| Ok(id == stamp), origin)?,
        "retained snapshot is not an ancestor of this volume",
    )
}

fn snapshot_sources(
    project: &str,
    name: &str,
    point: &str,
    volumes: &BTreeMap<String, Volume>,
) -> Result<BTreeMap<String, String>> {
    let mut names: BTreeMap<_, _> = volumes
        .keys()
        .map(|role| (role.clone(), format!("{name}-{role}")))
        .collect();
    let Some(stamp) = point.strip_prefix("pre-upgrade-").filter(|id| {
        project == "prod"
            && !id.is_empty()
            && id.len() <= 20
            && id.bytes().all(|b| b.is_ascii_digit())
    }) else {
        return Ok(names);
    };
    let mut originals = 0;
    for (role, canonical) in &mut names {
        let pool = &volumes[role].pool;
        let base = format!("storage-pools/{pool}/volumes/custom");
        let original = format!(
            "{}-{role}-retained-{stamp}",
            crate::local::retention_prefix(name)
        );
        let list = query(project, &format!("{base}?recursion=1"))?;
        let mut matches = list
            .as_array()
            .ok_or("invalid volume list")?
            .iter()
            .filter(|v| v["name"] == original);
        let Some(volume) = matches.next() else {
            continue;
        };
        require(
            matches.next().is_none()
                && volume["project"] == project
                && volume["content_type"] == "filesystem"
                && volume["config"]["zfs.block_mode"] != "true"
                && volume.get("used_by").is_some_and(|owners| {
                    owners.is_null() || owners.as_array().is_some_and(Vec::is_empty)
                }),
            "expected one detached original filesystem for this upgrade",
        )?;
        let snapshots = query(
            project,
            &format!("{base}/{canonical}/snapshots?recursion=1"),
        )?;
        for snapshot in snapshots.as_array().ok_or("invalid snapshot list")? {
            let full_name = snapshot["name"].as_str().ok_or("missing snapshot name")?;
            require(
                full_name.rsplit('/').next() != Some(point),
                "ambiguous pre-upgrade snapshot",
            )?;
        }
        let original_dataset = dataset(project, pool, &original)?;
        trial_ancestor(
            dataset(project, pool, canonical)?,
            original_dataset
                .strip_suffix(stamp)
                .ok_or("invalid retained volume")?,
            stamp,
            |d| Ok(crate::local::zfs("origin", d)?),
        )?;
        *canonical = original;
        originals += 1;
    }
    require(
        originals == 0 || originals == volumes.len(),
        "incomplete retained original set",
    )?;
    Ok(names)
}

pub fn recovery(
    project: &str,
    name: &str,
    point: &str,
    volumes: &BTreeMap<String, Volume>,
) -> Result<Recovery> {
    if project == "prod" && crate::local::rolling_point(point) {
        let record = crate::rolling::read(name, point)?;
        record.check()?;
        require(
            record.recovery.volumes == *volumes,
            "retained snapshot layout changed",
        )?;
        return Ok(record.recovery);
    }
    require(
        point.starts_with("pre-upgrade-") || point.starts_with("pre-rollback-"),
        "invalid recovery point",
    )?;
    require(
        point
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid recovery point",
    )?;
    let sources = snapshot_sources(project, name, point, volumes)?;
    let mut recovery = None;
    for (role, volume) in volumes {
        let snapshot = query(
            project,
            &format!(
                "storage-pools/{}/volumes/custom/{}/snapshots/{point}",
                volume.pool, sources[role]
            ),
        )?;
        let record: Recovery = serde_json::from_str(
            snapshot["description"]
                .as_str()
                .ok_or("recovery snapshot metadata missing")?,
        )?;
        require(
            record.schema == 1
                && record.point == point
                && record.project == project
                && record.instance == name
                && record.volumes.keys().eq(volumes.keys())
                && snapshot["expires_at"] == "0001-01-01T00:00:00Z",
            "recovery point does not contain the complete matching service volume set",
        )?;
        validate_layout(&record.volumes)?;
        require(
            recovery.as_ref().is_none_or(|previous| previous == &record),
            "recovery snapshots belong to different recovery points",
        )?;
        recovery = Some(record);
    }
    recovery.ok_or_else(|| "missing recovery volumes".into())
}

pub fn restore(plan: &StoragePlan, point: &str, retention: &str, virtiofs: bool) -> Result<()> {
    // Prepare every recovered volume before switching any device. Snapshot copy
    // avoids destructive ZFS rollback and retains all subsequent writes.
    let sources = snapshot_sources(&plan.project, &plan.instance, point, &plan.from)?;
    for (role, to) in &plan.to {
        let from = &plan.from[role];
        let name = &sources[role];
        let temporary = format!(
            "{}-{role}-restore-{retention}",
            crate::local::retention_prefix(&plan.instance)
        );
        absent(&plan.project, &to.pool, &temporary)?;
        execute(incus(&plan.project).args([
            "storage",
            "volume",
            "copy",
            &format!("{}/{name}/{point}", from.pool),
            &format!("{}/{temporary}", to.pool),
        ]))?;
        if from.pool == to.pool {
            let source_dataset = dataset(&plan.project, &from.pool, name)?;
            let dataset = dataset(&plan.project, &to.pool, &temporary)?;
            let origin = String::from_utf8(output(
                cmd("zfs").args(["get", "-H", "-o", "value", "origin", &dataset]),
            )?)?;
            require(
                origin.trim() == format!("{}@snapshot-{point}", source_dataset),
                "same-pool recovery copy was not a native ZFS clone",
            )?;
        }
        execute(incus(&plan.project).args([
            "storage",
            "volume",
            "set",
            &to.pool,
            &temporary,
            &format!("size={}", to.size),
        ]))?;
    }
    switch(plan, retention, virtiofs, Switch::Restore)
}

pub(super) enum Switch {
    Restore,
    ReturnToOriginal,
}

pub(super) fn switch(
    plan: &StoragePlan,
    retention: &str,
    virtiofs: bool,
    mode: Switch,
) -> Result<()> {
    let prefix = crate::local::retention_prefix(&plan.instance);
    let (outgoing, incoming) = match mode {
        Switch::Restore => ("retained", "restore"),
        Switch::ReturnToOriginal => ("failed", "retained"),
    };
    for (role, to) in &plan.to {
        let from = &plan.from[role];
        let name = format!("{}-{role}", plan.instance);
        execute(incus(&plan.project).args(["config", "device", "remove", &plan.instance, role]))?;
        execute(incus(&plan.project).args([
            "storage",
            "volume",
            "rename",
            &from.pool,
            &name,
            &format!("{prefix}-{role}-{outgoing}-{retention}"),
        ]))?;
        execute(incus(&plan.project).args([
            "storage",
            "volume",
            "rename",
            &to.pool,
            &format!("{prefix}-{role}-{incoming}-{retention}"),
            &name,
        ]))?;
        let mut attach = incus(&plan.project);
        attach.args([
            "config",
            "device",
            "add",
            &plan.instance,
            role,
            "disk",
            &format!("pool={}", to.pool),
            &format!("source={name}"),
            &format!("path=/{role}"),
        ]);
        if virtiofs {
            attach.arg("io.bus=virtiofs");
        }
        execute(&mut attach)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_origin_requires_exact_chain_to_the_selected_shutdown() {
        let prefix = "fast/custom/prod_app-persist-retained-";
        let origin = |name: &str| -> Result<String> {
            let id = if name == "live" { "23" } else { "12" };
            Ok(format!("{prefix}{id}@snapshot-pre-upgrade-{id}"))
        };
        trial_ancestor("live".into(), prefix, "23", origin).unwrap();
        trial_ancestor("live".into(), prefix, "12", origin).unwrap();
        assert!(trial_ancestor("live".into(), prefix, "1", origin).is_err());
        assert!(trial_ancestor("live".into(), "foreign-", "23", origin).is_err());
        assert!(trial_ancestor("live".into(), prefix, "23", |_| Ok(format!(
            "{prefix}12@snapshot-pre-upgrade-23"
        )))
        .is_err());
    }

    fn layout() -> BTreeMap<String, Volume> {
        BTreeMap::from([
            (
                "persist".into(),
                Volume {
                    pool: "fast".into(),
                    size: "32GiB".into(),
                },
            ),
            (
                "persist-data".into(),
                Volume {
                    pool: "fast".into(),
                    size: "2TB".into(),
                },
            ),
        ])
    }

    #[test]
    fn only_contract_volume_roles_and_pools_are_accepted() {
        let good = layout();
        assert!(validate_layout(&good).is_ok());
        let mut secondary_bulk = good.clone();
        secondary_bulk.get_mut("persist-data").unwrap().pool = "bulk".into();
        assert!(validate_layout(&secondary_bulk).is_ok());
        let mut primary_only = good.clone();
        primary_only.remove("persist-data");
        assert!(validate_layout(&primary_only).is_ok());
        for (role, pool) in [
            ("persist", "bulk"),
            ("persist-data", "other"),
            ("data", "fast"),
        ] {
            let mut bad = good.clone();
            bad.insert(
                role.into(),
                Volume {
                    pool: pool.into(),
                    size: "1GiB".into(),
                },
            );
            assert!(validate_layout(&bad).is_err());
        }
        let mut bad = good;
        bad.remove("persist");
        assert!(validate_layout(&bad).is_err());
        assert!(validate_layout(&BTreeMap::new()).is_err());
    }

    #[test]
    fn sizes_are_bounded_positive_and_compare_in_bytes() {
        assert_eq!(bytes("2TB").unwrap(), 2_000_000_000_000);
        assert_eq!(bytes("2TiB").unwrap(), 2_199_023_255_552);
        assert_eq!(bytes("1024MiB").unwrap(), bytes("1GiB").unwrap());
        for bad in [
            "",
            "0",
            "0GiB",
            "-1GiB",
            "1.5GiB",
            "1 GiB",
            "1GiB/../",
            "18446744073709551615TiB",
        ] {
            assert!(bytes(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn trial_reserves_a_fifth_of_each_pool_plus_the_whole_batch() {
        assert_eq!(trial_free(1001, 17).unwrap(), 218);
        assert!(trial_free(0, 17).is_err());
        assert!(trial_free(100, u64::MAX).is_err());
    }
    #[test]
    fn capacity_refuses_insufficient_available_space() {
        let capacity = |available, required| {
            BTreeMap::from([(
                "fast".into(),
                Capacity {
                    total_bytes: available,
                    used_bytes: 0,
                    available_bytes: available,
                    required_free_bytes: required,
                },
            )])
        };
        assert!(check_capacity(capacity(100, 100)).is_ok());
        assert!(check_capacity(capacity(99, 100)).is_err());
    }

    fn plan() -> StoragePlan {
        StoragePlan {
            operation: "upgrade".into(),
            project: "test".into(),
            instance: "demo".into(),
            source: BackupSource {
                uuid: "uuid".into(),
                generation: "generation".into(),
                image: "a".repeat(64),
                revision: "b".repeat(40),
            },
            target_image: "c".repeat(64),
            from: layout(),
            to: layout(),
            recovery_point: None,
            recovery: None,
            resources: None,
        }
    }

    #[test]
    fn approval_is_bound_to_instance_root_operation_layout_and_recovery_point() {
        let original = plan();
        let token = original.token().unwrap();
        assert_eq!(token, plan().token().unwrap());
        assert!(!original.changed());
        for i in 0..9 {
            let mut changed = plan();
            match i {
                0 => changed.to.get_mut("persist-data").unwrap().pool = "bulk".into(),
                1 => changed.to.get_mut("persist-data").unwrap().size = "3TB".into(),
                2 => changed.source.uuid = "other".into(),
                3 => changed.source.generation = "other".into(),
                4 => changed.target_image = "d".repeat(64),
                5 => changed.operation = "rollback".into(),
                6 => changed.recovery_point = Some("pre-upgrade-1".into()),
                7 => changed.from.get_mut("persist").unwrap().size = "64GiB".into(),
                _ => {
                    changed.resources = Some(ResourcePlan {
                        source: changed.source.clone(),
                        target: changed.target_image.clone(),
                        changes: vec![ResourceChange {
                            resource: "limits.cpu".into(),
                            before: "1".into(),
                            after: "2".into(),
                        }],
                    })
                }
            }
            assert_ne!(token, changed.token().unwrap());
        }
        let mut changed = plan();
        changed.to.get_mut("persist-data").unwrap().size = "3TB".into();
        assert!(changed.verify_approval(None).is_err());
        assert!(changed.verify_approval(Some(&token)).is_err());
        let mut rollback = plan();
        rollback.operation = "rollback".into();
        assert!(rollback.verify_approval(None).is_err());
        assert!(original.verify_approval(Some(&token)).is_ok());
    }

    #[test]
    fn confirmation_lists_changes_capacity_and_retention_before_approval() {
        let mut plan = plan();
        plan.to.get_mut("persist").unwrap().size = "64GiB".into();
        plan.to.get_mut("persist-data").unwrap().pool = "bulk".into();
        let capacity = BTreeMap::from([(
            "bulk".into(),
            Capacity {
                total_bytes: 1000,
                used_bytes: 300,
                available_bytes: 700,
                required_free_bytes: 400,
            },
        )]);
        let summary = plan.summary_with_capacity(&capacity).unwrap();
        for expected in [
            "/persist:",
            "/persist-data:",
            "-> bulk",
            "Resize quota in place; no duplicate volume",
            "demo-persist-data-retained-OPERATION_ID",
            "700 bytes",
            "1000 bytes",
            "300 bytes",
            "400 bytes",
        ] {
            assert!(summary.contains(expected), "{summary}");
        }
        assert!(!summary.contains("demo-persist-retained-"));
        assert!(!summary.contains("DATA-LOSS WARNING"));
    }

    #[test]
    fn rollback_confirmation_warns_even_when_storage_layout_is_unchanged() {
        let mut plan = plan();
        plan.operation = "rollback".into();
        plan.recovery_point = Some("pre-upgrade-123".into());
        assert!(!plan.changed());
        let summary = plan.summary_with_capacity(&BTreeMap::new()).unwrap();
        for expected in [
            "pre-upgrade-123",
            &plan.source.image,
            &plan.target_image,
            "DATA-LOSS WARNING",
            "Newer writes remain in retained volumes",
            "/persist:",
            "/persist-data:",
        ] {
            assert!(summary.contains(expected), "{summary}");
        }
    }
}
