//! The candidate only ever sees native clones. Preserve both heads and
//! never discard writes. The caller owns the lock, NIC fence and health checks.
use super::*;

/// Each successful step retains its original set. Budget every intermediate
/// step too, before starting any service in a batch.
pub fn budget(reviews: &[upgrade::Review]) -> Result<()> {
    let mut volumes = Vec::new();
    let mut space = storage::TrialSpace::default();
    for review in reviews {
        let name = &review.service;
        let instance = query("prod", &format!("instances/{name}"))?;
        let current = storage::read("prod", name, &instance)?;
        space.add(name, &current, review.route.steps.len())?;
        for _ in &review.route.steps {
            volumes.extend(current.values().cloned());
        }
    }
    space.check()?;
    quota::retained("prod", volumes.iter())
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
    for v in plan.from.values() {
        storage::require_clone(&plan.project, &v.pool)?;
    }
    quota::retained(&plan.project, plan.from.values())
}

pub(super) fn retention(record: &Recovery) -> Result<&str> {
    record
        .point
        .strip_prefix("pre-upgrade-")
        .filter(|v| !v.is_empty() && v.len() <= 20 && v.bytes().all(|c| c.is_ascii_digit()))
        .ok_or_else(|| "missing shutdown snapshot ID".into())
}

fn stopped(project: &str, name: &str, record: &Recovery) -> Result<Value> {
    let guest = query(project, &format!("instances/{name}"))?;
    let cfg = &guest["config"];
    require(
        record.project == project
            && record.instance == name
            && guest["status"] == "Stopped"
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

pub(super) fn prepare(plan: &StoragePlan, record: &Recovery, virtiofs: bool) -> Result<()> {
    preflight(plan)?;
    plan.check()?;
    let project = &plan.project;
    let name = &plan.instance;
    let id = retention(record)?;
    let prefix = crate::local::retention_prefix(name);
    for (role, volume) in &plan.from {
        for suffix in ["retained", "restore", "failed"] {
            storage::absent(
                project,
                &volume.pool,
                &format!("{prefix}-{role}-{suffix}-{id}"),
            )?;
        }
    }
    let guest = stopped(project, name, record)?;
    require(
        record.source == plan.source
            && BackupSource::read(&guest)? == plan.source
            && storage::read(project, name, &guest)? == plan.from
            && storage::recovery(project, name, &record.point, &plan.from)? == *record,
        "expected the complete matching shutdown snapshot set",
    )?;
    storage::restore(plan, &record.point, id, virtiofs)?;
    let guest = stopped(project, name, record)?;
    require(
        BackupSource::read(&guest)? == plan.source
            && storage::read(project, name, &guest)? == plan.to,
        "guest or cloned volume layout changed",
    )?;
    for (role, volume) in &record.volumes {
        eprintln!("{name}  Clone depends on {}/{prefix}-{role}-retained-{id}/{}. Keep the original and its quota.", volume.pool, record.point);
    }
    Ok(())
}

// Check the complete detached set before switching any attachment. The
// native origin binds each candidate to a particular retained snapshot.
fn verify_originals(record: &Recovery) -> Result<()> {
    let project = &record.project;
    let name = &record.instance;
    let prefix = crate::local::retention_prefix(name);
    let id = retention(record)?;
    for (role, volume) in &record.volumes {
        let pool = &volume.pool;
        let retained = format!("{prefix}-{role}-retained-{id}");
        let path = format!("storage-pools/{pool}/volumes/custom/{retained}");
        let source = query(project, &path)?;
        let snapshot = query(project, &format!("{path}/snapshots/{}", record.point))?;
        let paired: Recovery = serde_json::from_str(
            snapshot["description"]
                .as_str()
                .ok_or("missing snapshot description")?,
        )?;
        require(
            source["content_type"] == "filesystem"
                && source.get("used_by").is_some_and(|owners| {
                    owners.is_null() || owners.as_array().is_some_and(Vec::is_empty)
                })
                && storage::bytes(
                    source["config"]["size"]
                        .as_str()
                        .ok_or("missing original quota")?,
                )? == storage::bytes(&volume.size)?
                && paired == *record
                && snapshot["expires_at"] == "0001-01-01T00:00:00Z",
            "original volume or recovery record changed during trial",
        )?;
        let canonical = storage::dataset(project, pool, &format!("{name}-{role}"))?;
        let original = storage::dataset(project, pool, &retained)?;
        let origin = format!("{original}@snapshot-{}", record.point);
        require(
            crate::local::zfs("origin", &canonical)? == origin,
            "candidate no longer depends on the original snapshot",
        )?;
        storage::check_head(&original, &origin)?;
        storage::absent(project, pool, &format!("{prefix}-{role}-failed-{id}"))?;
    }
    Ok(())
}

pub(super) fn recover(project: &str, name: &str, record: &Recovery, previous: &Spec) -> Result<()> {
    let prior = &record.source;
    let id = retention(record)?;
    let guest = stopped(project, name, record)?;
    let (_, pinned, kind, revision) = previous_image_spec(&config()?, project, name, &prior.image)?;
    require(
        pinned == *previous
            && revision == prior.revision
            && guest["config"]["user.service.kind"] == kind,
        "prior image or deployment changed during trial",
    )?;
    let plan = StoragePlan::new(
        "rollback",
        project,
        name,
        &guest,
        &prior.image,
        &previous.volumes,
    )?;
    require(
        !plan.changed() && plan.from == record.volumes,
        "candidate volume layout changed during trial",
    )?;
    verify_originals(record)?;
    require(
        BackupSource::read(&stopped(project, name, record)?)? == plan.source,
        "trial root changed before paired recovery",
    )?;
    storage::switch(
        &plan,
        id,
        previous.instance_type == "virtual-machine",
        storage::Switch::ReturnToOriginal,
    )?;
    let restored = stopped(project, name, record)?;
    require(
        BackupSource::read(&restored)? == plan.source
            && storage::read(project, name, &restored)? == plan.to
            && storage::recovery(project, name, &record.point, &plan.to)? == *record,
        "failed trial root or restored volume layout changed",
    )?;
    execute(incus(project).args(["rebuild", &prior.image, name]))?;
    set(
        project,
        name,
        &[format!("user.service.revision={revision}")],
    )?;
    let restored = stopped(project, name, record)?;
    let actual = BackupSource::read(&restored)?;
    require(
        actual.image == prior.image
            && actual.revision == prior.revision
            && storage::read(project, name, &restored)? == plan.to,
        "paired recovery did not restore the exact root and persistent layout",
    )
}
