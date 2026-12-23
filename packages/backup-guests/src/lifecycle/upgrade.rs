//! Forward-only release transitions. The locked worker repeats this check.
use super::*;

pub type Version = [u64; 3];

pub fn version(s: &str) -> Result<Version> {
    let mut parts = s.split('.');
    let mut result = [0; 3];
    for value in &mut result {
        let field = parts.next().ok_or("missing release version component")?;
        *value = field.parse()?;
        require(field == value.to_string(), "noncanonical release version")?;
    }
    require(parts.next().is_none(), "expected MAJOR.MINOR.PATCH")?;
    Ok(result)
}

fn stops(current: Version, target: Version, via: &[String]) -> Result<Vec<Version>> {
    require(current < target, "upgrade requires a strictly newer release. Use backup restore for an older root and its matching data")?;
    let steps = via.iter().map(|s| version(s)).collect::<Result<Vec<_>>>()?;
    require(
        steps.windows(2).all(|w| w[0] < w[1]) && steps.iter().all(|v| *v < target),
        "upgrade_via must list strictly increasing releases below the target",
    )?;
    Ok(steps.into_iter().filter(|v| *v > current).collect())
}

fn verified(p: &Value) -> bool {
    p.as_object().is_some_and(|map| {
        map.iter().any(|(k, v)| {
            v == "verified"
                && k.strip_prefix("user.service.artifact-")
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        })
    })
}

// Call only after pinned_spec has validated this image against the checkout.
fn release(config: &Config, image: &Value, kind: &str, target: bool) -> Result<Version> {
    let p = &image["properties"];
    require(
        !target || verified(p),
        "upgrade target lacks verified import evidence",
    )?;
    let revision = p["user.service.revision"]
        .as_str()
        .ok_or("missing revision")?;
    require(
        hex(revision, &[40, 64]) && name(kind),
        "invalid release identity",
    )?;
    let source = String::from_utf8(output(
        as_user(config, "git")?
            .arg("-C")
            .arg(&config.checkout)
            .args(["show", &format!("{revision}:guests/{kind}/VERSION")]),
    )?)?;
    let v = source.strip_suffix('\n').unwrap_or(&source);
    require(
        p["user.service.version"] == v,
        "image version differs from its pinned Git release",
    )?;
    version(v)
}

pub(super) fn check(
    config: &Config,
    kind: &str,
    before: &Value,
    after: &Value,
    spec: &Spec,
) -> Result<()> {
    let (old, new) = std::thread::scope(|scope| -> Result<_> {
        let current =
            scope.spawn(|| release(config, before, kind, false).map_err(|e| e.to_string()));
        let next = release(config, after, kind, true)?;
        Ok((current.join().map_err(|_| "release lookup failed")??, next))
    })?;
    require(
        stops(old, new, &spec.upgrade_via)?.is_empty(),
        "required intermediate release missing. Use deploy upgrade to plan all steps",
    )
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub version: String,
    pub image: String,
    revision: String,
    spec: Spec,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Route {
    uuid: String,
    from: String,
    pub steps: Vec<Step>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub service: String,
    pub route: Route,
    pub token: String,
}

impl Review {
    pub fn new(config: &Config, service: &str, target: &str) -> Result<(Self, String)> {
        let route = path(config, service, target)?;
        let first = route.steps.first().ok_or("empty upgrade route")?;
        let (token, mut summary) = review_root_change(config, "prod", service, &first.image, None)?;
        for pair in route.steps.windows(2) {
            if pair[0].spec.backup != pair[1].spec.backup {
                let policy = pair[1]
                    .spec
                    .backup
                    .clone()
                    .unwrap_or_else(crate::policy::Policy::legacy);
                summary.push_str(&format!(
                    "  Backup policy at {}   {}\n",
                    pair[1].version,
                    policy.summary()?
                ));
            }
        }
        Ok((
            Self {
                service: service.into(),
                route,
                token,
            },
            summary,
        ))
    }

    // Rebind each approved step to the current service before the safety
    // capture. The lock supervisor independently checks the storage plan.
    pub fn execute(
        &self,
        config: &Config,
        mut apply: impl FnMut(&Step, &str) -> Result<()>,
    ) -> Result<()> {
        let steps = &self.route.steps;
        let target = &steps.last().ok_or("empty upgrade route")?.image;
        for (i, step) in steps.iter().enumerate() {
            let current = path(config, &self.service, target)?;
            let before = if i == 0 {
                &self.route.from
            } else {
                &steps[i - 1].image
            };
            require(
                current.uuid == self.route.uuid
                    && current.from == *before
                    && current.steps == steps[i..],
                "upgrade route changed. Review again",
            )?;
            let token = if i == 0 {
                self.token.clone()
            } else {
                review_root_change(config, "prod", &self.service, &step.image, Some(before))?.0
            };
            println!(
                "Upgrading {} to {} ({}/{})",
                self.service,
                step.version,
                i + 1,
                steps.len()
            );
            apply(step, &token)?;
        }
        Ok(())
    }
}

// Resolve every prerequisite before starting downtime. Nested requirements
// are finite because every edge goes to a strictly earlier release.
fn path(config: &Config, service: &str, target: &str) -> Result<Route> {
    require(
        name(service) && hex(target, &[64]),
        "invalid service or target",
    )?;
    let (instance, inventory) = std::thread::scope(|scope| -> Result<_> {
        let images = scope.spawn(|| query("prod", "images?recursion=1").map_err(|e| e.to_string()));
        let instance = query("prod", &format!("instances/{service}"))?;
        Ok((
            instance,
            images.join().map_err(|_| "image inventory failed")??,
        ))
    })?;
    let source = BackupSource::read(&instance)?;
    let all = inventory.as_array().ok_or("missing images")?;
    let installed = all
        .iter()
        .find(|i| i["fingerprint"] == source.image)
        .ok_or("installed image unavailable")?;
    let (_, kind, revision) = pinned_spec(config, &source.image, installed)?;
    require(
        instance["config"]["user.service.kind"] == kind && source.revision == revision,
        "source changed",
    )?;
    let current = release(config, installed, &kind, false)?;
    let mut images = BTreeMap::new();
    let mut goal = None;
    for image in all {
        let p = &image["properties"];
        if p["user.service.kind"] != kind
            || p["user.service.repository"] != config.repository
            || !verified(p)
        {
            continue;
        }
        let v = version(
            p["user.service.version"]
                .as_str()
                .ok_or("missing version")?,
        )?;
        let fp = image["fingerprint"].as_str().ok_or("missing fingerprint")?;
        if fp == target {
            goal = Some(v);
        }
        require(
            images.insert(v, (fp, image)).is_none(),
            "conflicting releases",
        )?;
    }
    let mut pending =
        BTreeSet::from([goal.ok_or("target is not a verified release of this service")?]);
    let mut steps = BTreeMap::new();
    while let Some(v) = pending.pop_last() {
        let (fp, image) = *images.get(&v).ok_or_else(|| {
            format!(
                "Import required release {kind} {}.{}.{} before upgrading",
                v[0], v[1], v[2]
            )
        })?;
        let (spec, actual, revision) = pinned_spec(config, fp, image)?;
        require(
            actual == kind
                && release(config, image, &kind, true)? == v
                && spec.instance_type == instance["type"],
            "upgrade contract mismatch",
        )?;
        pending.extend(stops(current, v, &spec.upgrade_via)?);
        steps.insert(
            v,
            Step {
                version: format!("{}.{}.{}", v[0], v[1], v[2]),
                image: fp.into(),
                revision,
                spec,
            },
        );
    }
    Ok(Route {
        uuid: source.uuid,
        from: source.image,
        steps: steps.into_values().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orders_numerically_and_refuses_backward_or_ambiguous_routes() {
        let old = version("1.9.0").unwrap();
        let new = version("1.10.0").unwrap();
        assert!(stops(old, old, &[]).is_err());
        assert!(stops(new, old, &[]).is_err());
        for v in ["1.02.0", "1.0", "1.0.0-beta", "1.0.0.1"] {
            assert!(version(v).is_err());
        }
        for via in [
            vec!["1.9.1".into(), "1.9.1".into()],
            vec!["1.10.0".into()],
            vec!["1.9.4".into(), "1.9.2".into()],
        ] {
            assert!(stops(old, new, &via).is_err());
        }
        assert_eq!(
            stops(old, new, &["1.8.0".into(), "1.9.1".into()]).unwrap(),
            [[1, 9, 1]]
        );
        assert!(!verified(&json!({"user.service.artifact-":"verified"})));
    }
}
