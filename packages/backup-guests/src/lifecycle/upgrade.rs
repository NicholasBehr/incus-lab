//! Forward-only release transitions. The locked worker repeats this check.
use super::*;

pub type Version = [u64; 3];

/// Read only from the installed Git revision. A candidate can never opt itself in.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum Policy {
    Manual {},
    Automatic { allow: Scope },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Patch,
    Minor,
}

impl Default for Policy {
    fn default() -> Self {
        Self::Manual {}
    }
}

impl Policy {
    pub fn is_manual(&self) -> bool {
        matches!(self, Self::Manual {})
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Manual {} => "manual",
            Self::Automatic {
                allow: Scope::Patch,
            } => "patch",
            Self::Automatic {
                allow: Scope::Minor,
            } => "minor",
        }
    }

    pub fn state(self) -> Result<&'static str> {
        Ok(if self.is_manual() {
            "manual"
        } else if !std::path::Path::new("/etc/incus-automatic-guests").try_exists()? {
            "disabled"
        } else if std::path::Path::new("/var/lib/incus-backup/automatic-paused").try_exists()? {
            "paused"
        } else {
            "enabled"
        })
    }

    fn permits(self, old: Version, new: Version) -> bool {
        old < new
            && match self {
                Self::Manual {} => false,
                Self::Automatic {
                    allow: Scope::Patch,
                } => old[..2] == new[..2],
                Self::Automatic {
                    allow: Scope::Minor,
                } => old[0] == new[0],
            }
    }
}

fn validate_step(
    installed: &Spec,
    candidate: &Spec,
    props: &Value,
    revision: &str,
) -> Result<bool> {
    require(
        verified(props)
            && props["user.service.attested"] == revision
            && props["user.service.revision"] == revision
            && hex(revision, &[40, 64]),
        "automatic upgrade requires a GitHub attestation for every release",
    )?;
    // Only route metadata may differ. Future contract fields default to manual review.
    let mut expected = installed.clone();
    expected.upgrade_via.clone_from(&candidate.upgrade_via);
    Ok(expected == *candidate)
}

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
    pub(super) spec: Spec,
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

pub fn automatic(config: &Config, service: &str) -> Result<Option<Review>> {
    let Some((route, _)) = path(config, service, None)? else {
        return Ok(None);
    };
    let first = route.steps.first().ok_or("empty automatic upgrade route")?;
    let (token, _) = review_root_change(config, "prod", service, &first.image, Some(&route.from))?;
    Ok(Some(Review {
        service: service.into(),
        route,
        token,
    }))
}

impl Review {
    pub fn new(config: &Config, service: &str, target: &str) -> Result<(Self, String)> {
        let (route, _) = path(config, service, Some(target))?.ok_or("upgrade route unavailable")?;
        let first = route.steps.first().ok_or("empty upgrade route")?;
        let (token, mut summary) = review_root_change(config, "prod", service, &first.image, None)?;
        for pair in route.steps.windows(2) {
            let (a, b) = (&pair[0].spec, &pair[1].spec);
            let unchanged = a.cpu == b.cpu
                && a.memory == b.memory
                && a.root_size == b.root_size
                && a.volumes == b.volumes
                && a.unbacked_data == b.unbacked_data;
            require(unchanged, &format!(
                "resource or storage changes at {} require a separate review. Upgrade through {} first",
                pair[1].version, pair[0].version
            ))?;
            if pair[0].spec.upgrade != pair[1].spec.upgrade {
                summary.push_str(&format!(
                    "  Upgrade policy at {}   {}\n",
                    pair[1].version,
                    pair[1].spec.upgrade.label()
                ));
            }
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
        let review = Self {
            service: service.into(),
            route,
            token,
        };
        trial::budget(std::slice::from_ref(&review))?;
        Ok((review, summary))
    }

    // Rebind each approved step to the current service before the safety
    // capture. The lock supervisor independently checks the storage plan.
    pub fn execute(
        &self,
        config: &Config,
        apply: impl FnMut(&Step, &str) -> Result<()>,
    ) -> Result<()> {
        self.execute_steps(config, false, apply)
    }

    pub fn execute_automatic(
        &self,
        config: &Config,
        apply: impl FnMut(&Step, &str) -> Result<()>,
    ) -> Result<()> {
        self.execute_steps(config, true, apply)
    }

    fn execute_steps(
        &self,
        config: &Config,
        automatic: bool,
        mut apply: impl FnMut(&Step, &str) -> Result<()>,
    ) -> Result<()> {
        let steps = &self.route.steps;
        let target = &steps.last().ok_or("empty upgrade route")?.image;
        for (i, step) in steps.iter().enumerate() {
            let (current, from) = path(
                config,
                &self.service,
                (!automatic).then_some(target.as_str()),
            )?
            .ok_or("automatic upgrade no longer eligible")?;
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
            crate::progress::emit(
                &self.service,
                crate::progress::Event::Versions(
                    format!("{}.{}.{}", from[0], from[1], from[2]),
                    step.version.clone(),
                ),
            );
            apply(step, &token)?;
        }
        Ok(())
    }
}

// Resolve every prerequisite before starting downtime. Nested requirements
// are finite because every edge goes to a strictly earlier release.
fn path(config: &Config, service: &str, target: Option<&str>) -> Result<Option<(Route, Version)>> {
    require(
        name(service) && target.is_none_or(|fp| hex(fp, &[64])),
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
    let (contract, kind, revision) = pinned_spec(config, &source.image, installed)?;
    require(
        instance["config"]["user.service.kind"] == kind && source.revision == revision,
        "source changed",
    )?;
    if target.is_none()
        && (instance["status"] != "Running" || contract.upgrade.state()? != "enabled")
    {
        return Ok(None);
    }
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
        if Some(fp) == target {
            goal = Some(v);
        }
        require(
            images.insert(v, (fp, image)).is_none(),
            "conflicting releases",
        )?;
    }
    if target.is_none() {
        goal = images
            .keys()
            .rev()
            .copied()
            .find(|&v| contract.upgrade.permits(current, v));
        if goal.is_none() {
            return Ok(None);
        }
    }
    let mut pending =
        BTreeSet::from([goal.ok_or("target is not a verified release of this service")?]);
    let mut steps = BTreeMap::new();
    let mut needs_approval = false;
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
        if target.is_none() {
            require(
                contract.upgrade.permits(current, v),
                "release exceeds installed automatic upgrade scope",
            )?;
            if instance["config"]["user.service.failed-upgrade"] == fp {
                eprintln!("{service}: deferring previously failed release {fp}. Review before a manual retry.");
                return Ok(None);
            }
            needs_approval |= !validate_step(&contract, &spec, &image["properties"], &revision)?;
        }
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
    if needs_approval {
        eprintln!("{service}: deployment contract changed, approval required. Run deploy upgrade {service} --plan");
        return Ok(None);
    }
    Ok(Some((
        Route {
            uuid: source.uuid,
            from: source.image,
            steps: steps.into_values().collect(),
        },
        current,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_policy_limits_every_hop_and_defaults_to_manual() {
        let old = [1, 9, 9];
        for (policy, patch, minor, major) in [
            (Policy::default(), false, false, false),
            (
                Policy::Automatic {
                    allow: Scope::Patch,
                },
                true,
                false,
                false,
            ),
            (
                Policy::Automatic {
                    allow: Scope::Minor,
                },
                true,
                true,
                false,
            ),
        ] {
            assert_eq!(policy.permits(old, [1, 9, 10]), patch);
            assert_eq!(policy.permits(old, [1, 10, 0]), minor);
            assert_eq!(policy.permits(old, [2, 0, 0]), major);
            assert!(!policy.permits(old, old));
            assert!(!policy.permits(old, [1, 9, 8]));
        }
        for invalid in [
            json!({"mode":"manual", "allow":"all"}),
            json!({"mode":"automatic"}),
            json!({"mode":"automatic","allow":"latest"}),
            json!({"mode":"automatic","allow":"all"}),
        ] {
            assert!(serde_json::from_value::<Policy>(invalid).is_err());
        }
    }

    #[test]
    fn only_route_metadata_may_change_without_review() {
        let mut installed: Spec = serde_json::from_value(json!({
            "schema":2, "instance_type":"container","profile":"prod","root_size":"4GiB","volumes":{},
            "cpu":"2", "memory":"4GiB","nesting":false,"health":[["true"]]
        })).unwrap();
        assert!(installed.upgrade.is_manual());
        installed.upgrade = Policy::Automatic {
            allow: Scope::Minor,
        };
        installed.backup = Some(crate::policy::Policy::legacy());
        let revision = "a".repeat(40);
        let mut props =
            json!({"user.service.revision": revision,"user.service.artifact-123":"verified"});
        let mut candidate = installed.clone();
        candidate.upgrade_via = vec!["1.0.1".into()];
        assert!(validate_step(&installed, &candidate, &props, &revision).is_err());
        props["user.service.attested"] = json!("b".repeat(40));
        assert!(validate_step(&installed, &candidate, &props, &revision).is_err());
        props["user.service.attested"] = json!(revision);
        assert!(validate_step(&installed, &candidate, &props, &revision).unwrap());
        for mutation in [
            Spec {
                memory: "12GiB".into(),
                ..candidate.clone()
            },
            Spec {
                cpu: "4".into(),
                ..candidate.clone()
            },
            Spec {
                nesting: true,
                ..candidate.clone()
            },
            Spec {
                health: vec![],
                ..candidate.clone()
            },
            Spec {
                backup: None,
                ..candidate.clone()
            },
            Spec {
                upgrade: Policy::Automatic {
                    allow: Scope::Patch,
                },
                ..candidate.clone()
            },
        ] {
            assert!(!validate_step(&installed, &mutation, &props, &revision).unwrap());
        }
    }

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
