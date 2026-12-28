//! The only path back to the network is an explicit commit after offline health.
//! Never put unfencing in Drop. The durable lifecycle marker guards interruptions.
use super::*;
use crate::progress::{emit, Event};

fn phase<T>(service: &str, label: &str, run: impl FnOnce() -> Result<T>) -> Result<T> {
    emit(service, Event::Phase(label.into()));
    let start = Instant::now();
    let result = run();
    emit(
        service,
        Event::Timing(label.into(), start.elapsed().as_millis() as u64),
    );
    result
}

struct Fence<'a> {
    plan: &'a StoragePlan,
    layout: &'a BTreeMap<String, Volume>,
    nic: Value,
    local: bool,
    autostart: Option<String>,
}

fn validate_nic(row: &Value) -> Result<()> {
    let nic = &row["expanded_devices"]["eth0"];
    require(
        nic["type"] == "nic"
            && (nic["name"].is_null() || nic["name"] == "eth0")
            && (row["devices"]["eth0"].is_null() || row["devices"]["eth0"] == *nic),
        "offline upgrade requires canonical eth0",
    )
}

pub(super) fn preflight(plan: &StoragePlan) -> Result<()> {
    let row = query(&plan.project, &format!("instances/{}", plan.instance))?;
    validate_nic(&row)?;
    for change in plan.resources.iter().flat_map(|r| &r.changes) {
        if change.resource.starts_with("limits.") {
            require(!change.before.is_empty() && row["config"][&change.resource] == change.before,
                "isolated resource changes require explicit instance limits, review inherited or missing limits first")?;
        }
    }
    trial::preflight(plan)?;
    plan.check()
}

impl<'a> Fence<'a> {
    fn install(op: &'a Operation) -> Result<Self> {
        let plan = &op.plan;
        let (p, n) = (&plan.project, &plan.instance);
        let guest = instance(p, n, &op.previous)?;
        require(
            guest["status"] == "Stopped" && BackupSource::read(&guest)? == plan.source,
            "expected stopped original guest before isolation",
        )?;
        validate_nic(&guest)?;
        let fence = Self {
            plan,
            layout: &plan.from,
            nic: guest["expanded_devices"]["eth0"].clone(),
            local: !guest["devices"]["eth0"].is_null(),
            autostart: guest["config"]["boot.autostart"]
                .as_str()
                .map(str::to_owned),
        };
        let saved = json!({"nic":fence.nic,"local":fence.local,"autostart":fence.autostart,"candidate":plan.target_image});
        set(
            p,
            n,
            &[
                "boot.autostart=false".into(),
                format!("user.service.isolation={saved}"),
            ],
        )?;
        if fence.local {
            execute(incus(p).args(["config", "device", "remove", n, "eth0"]))?;
        }
        execute(incus(p).args(["config", "device", "add", n, "eth0", "none"]))?;
        fence.check(
            &op.previous,
            &plan.source.image,
            &plan.source.revision,
            "Stopped",
        )?;
        Ok(fence)
    }

    fn check(&self, spec: &Spec, image: &str, revision: &str, status: &str) -> Result<()> {
        let plan = self.plan;
        let mut guest = query(&plan.project, &format!("instances/{}", plan.instance))?;
        let source = BackupSource::read(&guest)?;
        require(
            guest["status"] == status
                && source.uuid == plan.source.uuid
                && source.image == image
                && source.revision == revision
                && guest["expanded_config"]["boot.autostart"] == "false"
                && guest["devices"]["eth0"]["type"] == "none"
                && guest["expanded_devices"]
                    .as_object()
                    .is_some_and(|ds| ds.values().all(|d| d["type"] != "nic"))
                && &storage::read(&plan.project, &plan.instance, &guest)? == self.layout,
            "offline trial identity, network fence or volume layout changed",
        )?;
        // Reuse full production validation for all other devices and settings.
        guest["expanded_devices"]["eth0"] = self.nic.clone();
        validate_instance(&guest, &plan.project, &plan.instance, spec)
    }

    fn stop(&self) -> Result<()> {
        let (p, n) = (&self.plan.project, &self.plan.instance);
        if query(p, &format!("instances/{n}"))?["status"] == "Running" {
            execute(incus(p).args(["stop", n, "--timeout", "120"]))?;
        }
        Ok(())
    }

    fn boot(&self, spec: &Spec, image: &str, revision: &str) -> Result<()> {
        let (p, n) = (&self.plan.project, &self.plan.instance);
        self.check(spec, image, revision, "Stopped")?;
        execute(incus(p).args(["start", n]))?;
        self.check(spec, image, revision, "Running")?;
        phase(n, "Offline health", || {
            timed(&format!("checking isolated health of {p}/{n}"), || {
                healthy(p, n, spec)
            })
        })
    }

    fn commit(self, spec: &Spec, image: &str, revision: &str) -> Result<()> {
        let (p, n) = (&self.plan.project, &self.plan.instance);
        self.check(spec, image, revision, "Running")?;
        emit(n, Event::Phase("Network release".into()));
        self.stop()?;
        self.check(spec, image, revision, "Stopped")?;
        // Never infer that the service is still private beyond this boundary.
        set(p, n, &["user.service.network-release=committing".into()])?;
        execute(incus(p).args(["config", "device", "remove", n, "eth0"]))?;
        if self.local {
            let mut add = incus(p);
            add.args(["config", "device", "add", n, "eth0", "nic"]);
            for (k, v) in self.nic.as_object().ok_or("missing original NIC")? {
                if k != "type" {
                    add.arg(format!("{k}={}", v.as_str().ok_or("invalid NIC property")?));
                }
            }
            execute(&mut add)?;
        }
        let guest = instance(p, n, spec)?;
        require(
            guest["status"] == "Stopped" && guest["expanded_devices"]["eth0"] == self.nic,
            "network differs from approved configuration",
        )?;
        set(
            p,
            n,
            &[format!(
                "boot.autostart={}",
                self.autostart.as_deref().unwrap_or("")
            )],
        )?;
        execute(incus(p).args(["start", n]))?;
        let guest = instance(p, n, spec)?;
        require(
            guest["status"] == "Running"
                && guest["expanded_devices"]["eth0"] == self.nic
                && guest["config"]["boot.autostart"].as_str() == self.autostart.as_deref()
                && guest["config"]["volatile.base_image"] == image,
            "committed instance failed to resume with its original network and startup policy",
        )?;
        emit(n, Event::DowntimeEnd);
        set(
            p,
            n,
            &[
                "user.service.isolation=".into(),
                "user.service.network-release=".into(),
            ],
        )
    }
}

// A failed Incus call can leave a subset of the approved changes applied.
// Never overwrite a third value during recovery.
fn reverse_limits(resources: &ResourcePlan, guest: &Value) -> Result<ResourcePlan> {
    let mut changes = Vec::new();
    for c in &resources.changes {
        if c.resource == "root" {
            continue; // Never shrink an expanded root during rollback.
        }
        let value = guest["config"][&c.resource]
            .as_str()
            .ok_or("missing local limit")?;
        require(
            guest["expanded_config"][&c.resource] == value,
            "effective limit changed",
        )?;
        if value == c.before {
            continue;
        }
        require(
            resource_change(&c.resource, value, &c.after)?.is_none(),
            "unexpected limit during rollback",
        )?;
        changes.push(ResourceChange {
            resource: c.resource.clone(),
            before: value.into(),
            after: c.before.clone(),
        });
    }
    Ok(ResourcePlan {
        source: resources.source.clone(),
        target: resources.source.image.clone(),
        changes,
    })
}

// Keep the shutdown pair under its original names. Reverse the rename
// before GUID-checked rollback. A partial rename cannot release the fence.
fn rename_data(plan: &StoragePlan, from: &str, to: &str) -> Result<()> {
    let (p, n) = (&plan.project, &plan.instance);
    let row = query(p, &format!("instances/{n}"))?;
    let pool = &plan.to["persist-data"].pool;
    let old = format!("{n}-{from}");
    let new = format!("{n}-{to}");
    require(
        row["status"] == "Stopped"
            && row["config"]["boot.autostart"] == "false"
            && row["devices"]["eth0"]["type"] == "none"
            && row["config"]["volatile.uuid"] == plan.source.uuid
            && row["devices"][from]["source"] == old
            && row["devices"][from]["pool"] == *pool
            && row["expanded_devices"][to].is_null(),
        "data migration lost its fence or device",
    )?;
    storage::absent(p, pool, &new)?;
    let guid = crate::local::zfs("guid", &storage::dataset(p, pool, &old)?)?;
    execute(incus(p).args(["config", "device", "remove", n, from]))?;
    execute(incus(p).args(["storage", "volume", "rename", pool, &old, &new]))?;
    require(
        crate::local::zfs("guid", &storage::dataset(p, pool, &new)?)? == guid,
        "renamed data filesystem changed",
    )?;
    execute(incus(p).args([
        "config",
        "device",
        "add",
        n,
        to,
        "disk",
        &format!("pool={pool}"),
        &format!("source={new}"),
        &format!("path=/{to}"),
    ]))
}

pub(super) fn run(op: &Operation, mut record: Recovery) -> Result<()> {
    let plan = &op.plan;
    let (p, n) = (&plan.project, &plan.instance);
    emit(n, Event::Phase("Fencing network".into()));
    let mut fence = Fence::install(op)?;
    if plan.changed() {
        // Record the actual quotas in the shutdown pair. Restoring a snapshot
        // must never silently undo an approved expansion.
        quota::replacement(plan)?;
        plan.resize_quotas()?;
        fence.layout = &plan.to;
        fence.check(
            &op.previous,
            &plan.source.image,
            &plan.source.revision,
            "Stopped",
        )?;
        record.volumes.clone_from(&plan.to);
    }
    emit(n, Event::Phase("Shutdown snapshots".into()));
    let record = &timed(&format!("snapshotting persistence for {p}/{n}"), || {
        storage::snapshot(p, n, &record.point, &record)
    })?;
    let checkpoint = trial::prepare(plan, record)?;
    let temporary = data::DataSnapshot::capture(&op.spec, plan, &record.point)?;
    let resources = plan.resources.as_ref().ok_or("missing approved limits")?;
    let mut renamed = plan.to.clone();
    let migrate = renamed.contains_key("persist-data") && op.spec.volumes.contains_key("data");
    if migrate {
        let data = renamed.remove("persist-data").unwrap();
        renamed.insert("data".into(), data);
    }
    let mut candidate = || -> Result<()> {
        fence.check(
            &op.previous,
            &plan.source.image,
            &plan.source.revision,
            "Stopped",
        )?;
        if !resources.changes.is_empty() {
            apply_resources(p, n, resources)?;
        }
        if migrate {
            rename_data(plan, "persist-data", "data")?;
            fence.layout = &renamed;
        }
        phase(n, "Isolated rebuild", || {
            timed(&format!("rebuilding isolated root for {p}/{n}"), || {
                execute(incus(p).args(["rebuild", &plan.target_image, n]))
            })
        })?;
        set(p, n, &[format!("user.service.revision={}", op.revision)])?;
        fence.boot(&op.spec, &plan.target_image, &op.revision)
    };
    if let Err(error) = candidate() {
        progress(&format!(
            "{n} isolated upgrade failed: {error}. Recovering the shutdown pair"
        ));
        emit(n, Event::Phase("Paired rollback".into()));
        fence.stop()?;
        set(
            p,
            n,
            &[format!("user.service.failed-upgrade={}", plan.target_image)],
        )?;
        if migrate && fence.layout.contains_key("data") {
            rename_data(plan, "data", "persist-data")?;
            fence.layout = &plan.to;
        }
        trial::recover(p, n, record, &op.previous, &checkpoint)?;
        if !resources.changes.is_empty() {
            fence.check(
                &op.previous,
                &plan.source.image,
                &plan.source.revision,
                "Stopped",
            )?;
            let restore = reverse_limits(resources, &query(p, &format!("instances/{n}"))?)?;
            apply_resources(p, n, &restore)?;
        }
        let old = &plan.source;
        fence.boot(&op.previous, &old.image, &old.revision)?;
        fence.commit(&op.previous, &old.image, &old.revision)?;
        if let Some(snapshot) = temporary {
            snapshot.release(plan, &op.previous)?;
        }
        emit(n, Event::RolledBack);
        return Err(format!("{n} isolated upgrade failed ({error}), paired rollback completed. Inspect and resolve the lifecycle marker before retrying").into());
    }
    fence.commit(&op.spec, &plan.target_image, &op.revision)?;
    if let Some(snapshot) = temporary {
        snapshot.release(plan, &op.spec)?;
    }
    set(
        p,
        n,
        &[
            "user.service.failed-upgrade=".into(),
            format!("user.service.accepted-trial={}", record.point),
        ],
    )?;
    println!("Completed isolated upgrade for {p}/{n}. Shutdown snapshot and previous root retained at {}.",record.point);
    Ok(())
}

#[test]
fn restores_only_applied_limits_and_refuses_unexpected_drift() {
    let plan: ResourcePlan = serde_json::from_value(json!({
        "source":{"uuid":"test","generation":"test","image":"old","revision":"test"},
        "target":"new","changes":[
            {"resource":"limits.cpu","before":"1","after":"2"},
            {"resource":"limits.memory","before":"1GiB","after":"2GiB"}
        ]
    }))
    .unwrap();
    let reverse = |cpu: &str, memory: &str| {
        let config = json!({"limits.cpu":cpu,"limits.memory":memory});
        reverse_limits(&plan, &json!({"config":config,"expanded_config":config}))
    };
    assert!(reverse("1", "1GiB").unwrap().changes.is_empty());
    let partial = reverse("2", "1GiB").unwrap();
    assert_eq!(partial.changes.len(), 1);
    assert_eq!(partial.changes[0].after, "1");
    assert_eq!(reverse("2", "2147483648").unwrap().changes[1].after, "1GiB");
    assert!(reverse("2", "3GiB").is_err());
}
