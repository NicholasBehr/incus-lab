//! Only discard private migration writes while stopped and network fenced.
use super::*;
use crate::local::zfs;

pub fn budget(reviews: &[upgrade::Review]) -> Result<()> {
    let mut space = storage::TrialSpace::default();
    for review in reviews {
        let name = &review.service;
        let instance = query("prod", &format!("instances/{name}"))?;
        let current = storage::read("prod", name, &instance)?;
        space.add(name, &current, review.route.steps.len())?;
    }
    space.check()
}

pub(super) fn preflight(plan: &StoragePlan) -> Result<()> {
    require(
        plan.operation == "upgrade"
            && !plan.changed()
            && plan
                .resources
                .as_ref()
                .is_some_and(|r| r.changes.is_empty()),
        "isolated trial requires unchanged storage and resources",
    )?;
    for (role, v) in &plan.from {
        safe_restore(&v.pool, &format!("{}-{role}", plan.instance))?;
    }
    Ok(())
}

fn safe_restore(pool: &str, vol: &str) -> Result<()> {
    let p = query("prod", &format!("storage-pools/{pool}"))?;
    let v = query(
        "prod",
        &format!("storage-pools/{pool}/volumes/custom/{vol}"),
    )?;
    for flag in [
        &p["config"]["volume.zfs.remove_snapshots"],
        &v["config"]["zfs.remove_snapshots"],
    ] {
        require(
            flag.is_null() || flag == "false",
            "disable automatic removal of newer snapshots before in-place upgrades",
        )?;
    }
    Ok(())
}

fn stopped(project: &str, name: &str, record: &Recovery) -> Result<Value> {
    let guest = query(project, &format!("instances/{name}"))?;
    let cfg = &guest["config"];
    require(
        record.project == project
            && record.instance == name
            && guest["status"] == "Stopped"
            && guest["expanded_config"]["boot.autostart"] == "false"
            && guest["expanded_devices"]["media"].is_null()
            && cfg["user.service.network-release"].is_null()
            && cfg["user.service.isolation"].is_string()
            && guest["name"] == name
            && guest["ephemeral"] == false
            && cfg["volatile.uuid"] == record.source.uuid
            && cfg["user.service.previous-image"] == record.source.image
            && cfg["user.service.recovery-point"] == record.point
            && guest["expanded_devices"]
                .as_object()
                .is_some_and(|devices| devices.values().all(|d| d["type"] != "nic")),
        "trial is no longer stopped, fenced or paired with the prior root",
    )?;
    Ok(guest)
}

const PREFIX: &str = "user.service.shutdown-";
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    uuid: String,
    // Role -> (filesystem GUID, snapshot GUID). Names alone are reusable.
    members: BTreeMap<String, (u64, u64)>,
}

fn newest(ds: &str, snapshot: &str) -> Result<()> {
    let names = String::from_utf8(output(cmd("zfs").args([
        "list",
        "-H",
        "-t",
        "snapshot",
        "-d",
        "1",
        "-s",
        "createtxg",
        "-o",
        "name",
        ds,
    ]))?)?;
    require(
        names.lines().last() == Some(snapshot),
        "shutdown snapshot is missing or superseded, refusing rollback",
    )
}

fn capture(record: &Recovery, latest: bool) -> Result<Checkpoint> {
    let name = &record.instance;
    require(
        storage::recovery("prod", name, &record.point, &record.volumes)? == *record,
        "shutdown pair changed",
    )?;
    let mut members = BTreeMap::new();
    for (role, v) in &record.volumes {
        let vol = format!("{name}-{role}");
        let ds = storage::dataset("prod", &v.pool, &vol)?;
        let snap = format!("{ds}@snapshot-{}", record.point);
        if latest {
            safe_restore(&v.pool, &vol)?;
            newest(&ds, &snap)?;
            require(zfs("mounted", &ds)? == "no", "shutdown volume is mounted")?;
        }
        members.insert(
            role.clone(),
            (zfs("guid", &ds)?.parse()?, zfs("guid", &snap)?.parse()?),
        );
    }
    Ok(Checkpoint {
        uuid: record.source.uuid.clone(),
        members,
    })
}

fn scratch_identity(record: &Recovery, spec: &Spec, offline: bool) -> Result<(u64, u64)> {
    let name = &record.instance;
    spec.check_scratch("prod", name)?;
    let vol = format!("{name}-scratch");
    let ds = storage::dataset("prod", "fast", &vol)?;
    let snap = format!("{ds}@snapshot-{}", record.point);
    if offline {
        safe_restore("fast", &vol)?;
        newest(&ds, &snap)?;
        require(zfs("mounted", &ds)? == "no", "scratch still mounted")?;
    }
    Ok((zfs("guid", &ds)?.parse()?, zfs("guid", &snap)?.parse()?))
}

fn complete(record: &Recovery, spec: &Spec) -> Result<Checkpoint> {
    let mut checkpoint = capture(record, true)?;
    if spec.scratch.is_some() {
        checkpoint
            .members
            .insert("scratch".into(), scratch_identity(record, spec, true)?);
    }
    Ok(checkpoint)
}

// Scratch is present only in the short-lived trial, never in Recovery or Borg.
pub(super) fn retire_scratch(
    record: &Recovery,
    spec: &Spec,
    checkpoint: &Checkpoint,
) -> Result<()> {
    if spec.scratch.is_none() {
        return Ok(());
    }
    let name = &record.instance;
    let guest = instance("prod", name, spec)?;
    let key = format!("{PREFIX}{}", record.point);
    require(
        guest["status"] == "Running"
            && guest["config"]["volatile.uuid"] == checkpoint.uuid
            && guest["config"][&key] == serde_json::to_string(checkpoint)?
            && checkpoint.members.get("scratch") == Some(&scratch_identity(record, spec, false)?),
        "trial scratch identity changed",
    )?;
    let mut retained = capture(record, false)?;
    retained
        .members
        .insert("scratch".into(), checkpoint.members["scratch"]);
    require(retained == *checkpoint, "trial checkpoint changed")?;
    retained.members.remove("scratch");
    execute(incus("prod").args([
        "storage",
        "volume",
        "snapshot",
        "delete",
        "fast",
        &format!("{name}-scratch"),
        &record.point,
    ]))?;
    set(
        "prod",
        name,
        &[format!("{key}={}", serde_json::to_string(&retained)?)],
    )
}

pub(super) fn prepare(plan: &StoragePlan, record: &Recovery, spec: &Spec) -> Result<Checkpoint> {
    preflight(plan)?;
    plan.check()?;
    let name = &plan.instance;
    let guest = stopped("prod", name, record)?;
    require(
        record.source == plan.source
            && BackupSource::read(&guest)? == plan.source
            && storage::read("prod", name, &guest)? == record.volumes
            && record.volumes == plan.from,
        "unexpected shutdown volume set",
    )?;
    if spec.scratch.is_some() {
        spec.check_scratch("prod", name)?;
        let vol = format!("{name}-scratch");
        safe_restore("fast", &vol)?;
        execute(incus("prod").args([
            "storage",
            "volume",
            "snapshot",
            "create",
            "--no-expiry",
            "fast",
            &vol,
            &record.point,
        ]))?;
    }
    let checkpoint = complete(record, spec)?;
    set(
        "prod",
        name,
        &[format!(
            "{PREFIX}{}={}",
            record.point,
            serde_json::to_string(&checkpoint)?
        )],
    )?;
    Ok(checkpoint)
}

pub(super) fn recover(
    project: &str,
    name: &str,
    record: &Recovery,
    previous: &Spec,
    checkpoint: &Checkpoint,
) -> Result<()> {
    let prior = &record.source;
    let (_, pinned, kind, revision) = previous_image_spec(&config()?, project, name, &prior.image)?;
    require(
        project == "prod" && pinned == *previous && revision == prior.revision,
        "previous root changed",
    )?;
    let validate = || -> Result<()> {
        let guest = stopped(project, name, record)?;
        // Media is detached for the entire trial. Scratch must still be
        // attached at the canonical path before restoring any member.
        let mut isolated = previous.clone();
        isolated.media = None;
        isolated.validate_auxiliary_devices(&guest, name)?;
        require(
            guest["config"]["user.service.kind"] == kind
                && storage::read(project, name, &guest)? == record.volumes
                && complete(record, previous)? == *checkpoint,
            "trial identity changed before paired recovery",
        )
    };
    // Preflight the entire set before each restore. An interrupted restore
    // leaves autostart disabled, eth0 masked and the lifecycle marker intact.
    validate()?;
    set(
        project,
        name,
        &[format!("user.service.restoring={}", record.point)],
    )?;
    for (role, v) in &record.volumes {
        validate()?;
        let vol = format!("{name}-{role}");
        progress(&format!(
            "restoring shutdown snapshot {vol}/{}",
            record.point
        ));
        execute(incus(project).args([
            "storage",
            "volume",
            "snapshot",
            "restore",
            &v.pool,
            &vol,
            &record.point,
        ]))?;
        let ds = storage::dataset(project, &v.pool, &vol)?;
        storage::check_head(&ds, &format!("{ds}@snapshot-{}", record.point))?;
    }
    if previous.scratch.is_some() {
        validate()?;
        let vol = format!("{name}-scratch");
        execute(incus(project).args([
            "storage",
            "volume",
            "snapshot",
            "restore",
            "fast",
            &vol,
            &record.point,
        ]))?;
        let ds = storage::dataset(project, "fast", &vol)?;
        storage::check_head(&ds, &format!("{ds}@snapshot-{}", record.point))?;
    }
    validate()?;
    execute(incus(project).args(["rebuild", &prior.image, name]))?;
    set(
        project,
        name,
        &[format!("user.service.revision={revision}")],
    )?;
    validate()?;
    let actual = BackupSource::read(&stopped(project, name, record)?)?;
    require(
        actual.image == prior.image && actual.revision == prior.revision,
        "paired recovery root mismatch",
    )?;
    set(project, name, &["user.service.restoring=".into()])
}

// A verified post-upgrade backup can retire earlier shutdown sets. Keep
// the latest pair for explicit restore and leave all unknown history alone.
pub fn cleanup(service: &str, identity: &Value) -> Result<()> {
    require(name(service), "invalid service")?;
    let guest = query("prod", &format!("instances/{service}"))?;
    let cfg = &guest["config"];
    let Some(current) = cfg["user.service.accepted-trial"].as_str() else {
        return Ok(());
    };
    let stamp = |p: &str| -> Result<u128> {
        Ok(p.strip_prefix("pre-upgrade-")
            .ok_or("invalid shutdown point")?
            .parse()?)
    };
    require(
        cfg["user.service.recovery-point"] == current
            && cfg["user.service.isolation"].is_null()
            && cfg["user.service.restoring"].is_null()
            && [
                "volatile.uuid",
                "volatile.uuid.generation",
                "volatile.base_image",
                "user.service.revision",
            ]
            .iter()
            .all(|&k| cfg[k].is_string() && cfg[k] == identity[k]),
        "upgrade changed before shutdown cleanup",
    )?;
    let volumes = storage::read("prod", service, &guest)?;
    for (key, val) in cfg.as_object().ok_or("missing service config")? {
        let Some(point) = key.strip_prefix(PREFIX) else {
            continue;
        };
        if stamp(point)? >= stamp(current)? {
            continue;
        }
        let checkpoint: Checkpoint =
            serde_json::from_str(val.as_str().ok_or("missing shutdown identity")?)?;
        let mut remove = vec![];
        for (role, v) in &volumes {
            let vol = format!("{service}-{role}");
            let ds = storage::dataset("prod", &v.pool, &vol)?;
            let snap = format!("{ds}@snapshot-{point}");
            if checkpoint.uuid != cfg["volatile.uuid"]
                || checkpoint.members.get(role).map(|m| m.0) != Some(zfs("guid", &ds)?.parse()?)
                || zfs("clones", &snap)? != "-"
                || zfs("userrefs", &snap)? != "0"
                || zfs("defer_destroy", &snap)? != "off"
            {
                break;
            }
            remove.push((&v.pool, vol));
        }
        if remove.len() != volumes.len() {
            eprintln!("{service} preserving moved or protected {point}");
            continue;
        }
        let record = storage::recovery("prod", service, point, &volumes)?;
        require(
            capture(&record, false)? == checkpoint,
            "shutdown snapshot identity changed",
        )?;
        for (pool, vol) in remove {
            execute(
                incus("prod").args(["storage", "volume", "snapshot", "delete", pool, &vol, point]),
            )?;
        }
        set("prod", service, &[format!("{key}=")])?;
    }
    Ok(())
}
