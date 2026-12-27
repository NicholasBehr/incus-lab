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
    nic: Value,
    media: Value,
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
    plan.check()?;
    trial::preflight(plan)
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
            media: guest["devices"]["media"].clone(),
            nic: guest["expanded_devices"]["eth0"].clone(),
            local: !guest["devices"]["eth0"].is_null(),
            autostart: guest["config"]["boot.autostart"]
                .as_str()
                .map(str::to_owned),
        };
        let saved = json!({"nic":fence.nic,"media":fence.media,"local":fence.local,"autostart":fence.autostart,"candidate":plan.target_image});
        set(
            p,
            n,
            &[
                "boot.autostart=false".into(),
                format!("user.service.isolation={saved}"),
            ],
        )?;
        if op.previous.media.is_some() {
            execute(incus(p).args(["config", "device", "remove", n, "media"]))?;
        }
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
                && storage::read(&plan.project, &plan.instance, &guest)? == plan.from,
            "offline trial identity, network fence or volume layout changed",
        )?;
        // Reuse full production validation for all other devices and settings.
        guest["expanded_devices"]["eth0"] = self.nic.clone();
        if spec.media.is_some() {
            require(
                guest["devices"]["media"].is_null() && guest["expanded_devices"]["media"].is_null(),
                "media was not fenced",
            )?;
            guest["devices"]["media"] = self.media.clone();
            guest["expanded_devices"]["media"] = self.media.clone();
        }
        spec.check_scratch(&plan.project, &plan.instance)?;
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
        spec.attach_aux(p, n, "media")?;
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
        if spec.scratch.is_some() {
            healthy(p, n, spec)?;
        }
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

pub(super) fn run(op: &Operation, record: &Recovery) -> Result<()> {
    let plan = &op.plan;
    let (p, n) = (&plan.project, &plan.instance);
    emit(n, Event::Phase("Fencing network".into()));
    let fence = Fence::install(op)?;
    let checkpoint = trial::prepare(plan, record, &op.previous)?;
    let candidate = || -> Result<()> {
        fence.check(
            &op.previous,
            &plan.source.image,
            &plan.source.revision,
            "Stopped",
        )?;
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
        trial::recover(p, n, record, &op.previous, &checkpoint)?;
        let old = &plan.source;
        fence.boot(&op.previous, &old.image, &old.revision)?;
        fence.commit(&op.previous, &old.image, &old.revision)?;
        trial::retire_scratch(record, &op.previous, &checkpoint)?;
        emit(n, Event::RolledBack);
        return Err(format!("{n} isolated upgrade failed ({error}), paired rollback completed. Inspect and resolve the lifecycle marker before retrying").into());
    }
    fence.commit(&op.spec, &plan.target_image, &op.revision)?;
    trial::retire_scratch(record, &op.spec, &checkpoint)?;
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
