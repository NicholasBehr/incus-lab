//! Incus charges project limits for configured sizes, including stopped guests
//! and retained volumes. This is separate from physical ZFS free space.
use super::*;
use storage::bytes;

#[derive(Default)]
struct Demand(BTreeMap<String, u64>);

impl Demand {
    fn add(&mut self, resource: &str, value: u64) -> Result<()> {
        let need = self.0.entry(resource.to_owned()).or_default();
        *need = need
            .checked_add(value)
            .ok_or("project quota demand overflow")?;
        Ok(())
    }

    fn disk(&mut self, pool: &str, size: u64) -> Result<()> {
        self.add("disk", size)?;
        self.add(&format!("disk.{pool}"), size)
    }

    fn fresh(spec: &Spec) -> Result<Self> {
        let mut demand = Self::retained(spec.volumes.values())?;
        demand.add("instances", 1)?;
        demand.add(
            if spec.instance_type == "container" {
                "containers"
            } else {
                "virtual-machines"
            },
            1,
        )?;
        let cpu = spec.cpu.parse::<u32>()?;
        require(cpu > 0, "CPU target must be a positive count")?;
        demand.add("cpu", cpu.into())?;
        demand.add("memory", bytes(&spec.memory)?)?;
        demand.disk("fast", bytes(&spec.root_size)?)?;
        Ok(demand)
    }

    fn retained<'a>(volumes: impl Iterator<Item = &'a Volume>) -> Result<Self> {
        let mut demand = Self::default();
        for volume in volumes {
            demand.disk(&volume.pool, bytes(&volume.size)?)?;
        }
        Ok(demand)
    }

    fn replacement(plan: &StoragePlan) -> Result<Self> {
        let mut demand = Self::default();
        for (role, to) in &plan.to {
            let from = &plan.from[role];
            let size = bytes(&to.size)?;
            let previous = bytes(&from.size)?;
            let growth = if plan.operation == "rollback" || from.pool != to.pool {
                // A copy exists alongside its source until explicit cleanup.
                // Cross-pool copy inherits the old quota before resizing.
                previous.max(size)
            } else {
                size.saturating_sub(previous)
            };
            demand.disk(&to.pool, growth)?;
        }
        for change in plan.resources.iter().flat_map(|p| &p.changes) {
            let delta = |parse: fn(&str) -> Result<u64>| -> Result<u64> {
                let before = if change.before.is_empty() {
                    0
                } else {
                    parse(&change.before)?
                };
                Ok(parse(&change.after)?.saturating_sub(before))
            };
            match change.resource.as_str() {
                "limits.cpu" => demand.add("cpu", delta(|v| Ok(v.parse()?))?)?,
                "limits.memory" => demand.add("memory", delta(bytes)?)?,
                "root" => demand.disk("fast", delta(bytes)?)?,
                _ => return Err("unknown resource in upgrade plan".into()),
            }
        }
        Ok(demand)
    }

    fn check(&self, state: &Value) -> Result<()> {
        for (key, need) in &self.0 {
            if *need == 0 {
                continue;
            }
            let r = &state["resources"][key];
            let limit = match r["limit"].as_i64() {
                Some(-1) => continue,
                Some(n) if n >= 0 => n as u64,
                _ => return Err(format!("Incus project limit unavailable for {key}").into()),
            };
            let used = r["usage"]
                .as_u64()
                .ok_or_else(|| format!("Incus project usage unavailable for {key}"))?;
            let available = limit.saturating_sub(used);
            if *need > available {
                return Err(format!(
                    "insufficient project quota for {key}: {available} available, {need} requested \
                     (disk and memory in bytes). Check retained resources."
                )
                .into());
            }
        }
        Ok(())
    }
    fn live(&self, project: &str) -> Result<()> {
        let mut state = query(project, &format!("projects/{project}/state"))?;
        // Incus omits uncapped pools from /state. Confirm the project config
        // independently before treating any missing resource as unlimited.
        for key in self.0.keys().filter(|key| key.starts_with("disk.")) {
            if state["resources"].get(key).is_none() {
                let info = query(project, &format!("projects/{project}"))?;
                let pool = key.strip_prefix("disk.").ok_or("invalid disk budget")?;
                let cfg = info["config"].as_object().ok_or("missing project config")?;
                require(
                    info["name"] == project
                        && project == "prod"
                        && !cfg.contains_key(&format!("limits.disk.pool.{pool}")),
                    "missing configured pool usage",
                )?;
                state["resources"][key] = json!({"limit": -1});
            }
        }
        self.check(&state)
    }
}

// Incus bills each configured volume even when ZFS initially shares every
// block with the source. Budget for every retained original in a batch.
pub(super) fn retained<'a>(project: &str, volumes: impl Iterator<Item = &'a Volume>) -> Result<()> {
    Demand::retained(volumes)?.live(project)
}

pub(super) fn fresh(project: &str, spec: &Spec) -> Result<()> {
    Demand::fresh(spec)?.live(project)
}

pub(super) fn replacement(plan: &StoragePlan) -> Result<()> {
    Demand::replacement(plan)?.live(&plan.project)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_trial_failures_charge_the_sum_of_the_configured_quotas() {
        let v = Volume {
            pool: "fast".into(),
            size: "1TB".into(),
        };
        let state = json!({"resources": {
            "disk": {"limit": -1},
            "disk.fast": {"limit": 3_000_000_000_000u64, "usage": 1_500_000_000_000u64}
        }});
        Demand::retained([&v].into_iter())
            .unwrap()
            .check(&state)
            .unwrap();
        assert!(Demand::retained([&v, &v].into_iter())
            .unwrap()
            .check(&state)
            .is_err());
    }

    #[test]
    fn growth_and_relocation_include_the_retained_source() {
        let source = BackupSource {
            uuid: "demo".into(),
            generation: "g".into(),
            image: "a".repeat(64),
            revision: "b".repeat(40),
        };
        let volumes = BTreeMap::from([(
            "persist-data".into(),
            Volume {
                pool: "fast".into(),
                size: "8GiB".into(),
            },
        )]);
        let mut plan = StoragePlan {
            operation: "upgrade".into(),
            project: "prod".into(),
            instance: "demo".into(),
            source: source.clone(),
            target_image: "c".repeat(64),
            from: volumes.clone(),
            to: volumes,
            recovery_point: None,
            recovery: None,
            resources: Some(ResourcePlan {
                source,
                target: "c".repeat(64),
                changes: vec![ResourceChange {
                    resource: "limits.cpu".into(),
                    before: "2".into(),
                    after: "4".into(),
                }],
            }),
        };
        plan.to.get_mut("persist-data").unwrap().size = "10GiB".into();
        let growth = Demand::replacement(&plan).unwrap();
        assert_eq!(growth.0["cpu"], 2);
        assert_eq!(growth.0["disk.fast"], 2 << 30);
        plan.operation = "rollback".into();
        assert_eq!(Demand::replacement(&plan).unwrap().0["disk.fast"], 10 << 30);
        plan.operation = "upgrade".into();
        plan.to.get_mut("persist-data").unwrap().pool = "bulk".into();
        plan.to.get_mut("persist-data").unwrap().size = "4GiB".into();
        assert_eq!(Demand::replacement(&plan).unwrap().0["disk.bulk"], 8 << 30);
    }

    #[test]
    fn kafka_fits_budget_then_a_concurrent_reservation_exhausts_the_pool() {
        let spec: Spec = serde_json::from_value(json!({
            "schema":1, "instance_type":"container", "profile":"default", "root_size":"8GiB",
            "volumes":{"persist":{"pool":"fast","size":"32GiB"}},
            "cpu":"2", "memory":"3GiB", "nesting":false, "health":[["/bin/true"]]
        }))
        .unwrap();
        let demand = Demand::fresh(&spec).unwrap();
        let mut state = json!({"resources":{
            "cpu":{"limit":-1},"memory":{"limit":10u64<<30,"usage":3u64<<30},
            "instances":{"limit":-1},"containers":{"limit":-1},"disk":{"limit":-1},
            "disk.fast":{"limit":88u64<<30,"usage":48u64<<30}
        }});
        demand.check(&state).unwrap();
        state["resources"]["disk.fast"]["usage"] = json!((48u64 << 30) + 1);
        assert!(demand
            .check(&state)
            .unwrap_err()
            .to_string()
            .contains("disk.fast"));
        state["resources"]["disk.fast"]["usage"] = json!(0);
        state["resources"]["memory"]["usage"] = json!(8u64 << 30);
        assert!(demand.check(&state).is_err());
        state["resources"]["memory"] = Value::Null;
        assert!(demand.check(&state).is_err());
    }
}
