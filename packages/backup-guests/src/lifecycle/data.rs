//! Independent /data filesystems use a fixed, role-bound name. Never
//! accept arbitrary host paths or archive an unbacked filesystem.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Unbacked {
    pub pool: String,
    pub source: String,
}
impl Unbacked {
    fn source(&self, project: &str) -> Result<String> {
        match project {
            "prod" => Ok(self.source.clone()),
            "test" => Ok(format!("mc-{}", self.source)),
            _ => Err("unknown data project".into()),
        }
    }
}

impl Spec {
    pub(super) fn validate_data_request(&self, kind: &str) -> Result<()> {
        let Some(v) = &self.unbacked_data else {
            return require(
                kind != "media-library",
                "media-library requires independent bulk data",
            );
        };
        let allowed = if kind == "media-library" {
            v.pool == "bulk" && v.source == "library"
        } else {
            matches!(v.pool.as_str(), "fast" | "bulk") && v.source == format!("{kind}-scratch")
        };
        require(
            allowed
                && !self.nesting
                && self.instance_type == "container"
                && self.volumes.len() == 1
                && self.volumes.contains_key("persist"),
            "invalid independent data declaration",
        )
    }

    pub fn check_unbacked_data(&self, project: &str) -> Result<()> {
        let Some(data) = &self.unbacked_data else {
            return Ok(());
        };
        let volume = query(
            project,
            &format!(
                "storage-pools/{}/volumes/custom/{}",
                data.pool,
                data.source(project)?
            ),
        )?;
        require(
            query(project, &format!("storage-pools/{}", data.pool))?["driver"] == "zfs"
                && volume["type"] == "custom"
                && volume["content_type"] == "filesystem"
                && ["zfs.block_mode", "security.shifted"]
                    .iter()
                    .all(|key| volume["config"][key].is_null() || volume["config"][key] == "false"),
            "initialize the independent data filesystem before deployment",
        )
    }

    pub fn check_unbacked_data_owner(&self, project: &str, owner: Option<&str>) -> Result<()> {
        let Some(data) = &self.unbacked_data else {
            return Ok(());
        };
        let volume = query(
            project,
            &format!(
                "storage-pools/{}/volumes/custom/{}",
                data.pool,
                data.source(project)?
            ),
        )?;
        let users = volume["used_by"]
            .as_array()
            .ok_or("missing data attachments")?;
        require(
            users.iter().all(|u| {
                owner.is_some_and(|name| u == &format!("/1.0/instances/{name}?project={project}"))
            }),
            "data already attached to another instance",
        )
    }

    pub fn attach_unbacked_data(&self, project: &str, name: &str) -> Result<()> {
        if let Some(data) = &self.unbacked_data {
            self.check_unbacked_data_owner(project, None)?;
            execute(incus(project).args([
                "config",
                "device",
                "add",
                name,
                "data",
                "disk",
                &format!("pool={}", data.pool),
                &format!("source={}", data.source(project)?),
                "path=/data",
                "readonly=false",
            ]))?;
        }
        Ok(())
    }

    pub(super) fn validate_data_device(&self, instance: &Value) -> Result<()> {
        let Some(data) = &self.unbacked_data else {
            return Ok(());
        };
        let cfg = &instance["expanded_config"];
        self.validate_data_request(cfg["user.service.kind"].as_str().unwrap_or_default())?;
        let project = cfg["user.service.project"].as_str().unwrap_or_default();
        let disk = json!({"type":"disk","path":"/data","pool":data.pool,"source":data.source(project)?,"readonly":"false"});
        require(
            instance["type"] == "container"
                && cfg["security.privileged"] == "false"
                && cfg["security.nesting"] == "false"
                && instance["devices"]["data"] == disk
                && instance["expanded_devices"]["data"] == disk,
            "unexpected data device or privileges",
        )
    }
}

// Separate from Recovery.volumes: never archive or automatically roll back
// external bytes. The isolated worker has /data masked. Leave the snapshot
// for inspection on interrupted or unhealthy upgrades.
pub(super) struct DataSnapshot {
    point: String,
    dataset: String,
    guid: String,
}
impl DataSnapshot {
    pub(super) fn capture(spec: &Spec, plan: &StoragePlan, point: &str) -> Result<Option<Self>> {
        let Some(data) = &spec.unbacked_data else {
            return Ok(None);
        };
        let project = &plan.project;
        let vol = &data.source(project)?;
        spec.check_unbacked_data_owner(project, Some(&plan.instance))?;
        let dataset = storage::dataset(project, &data.pool, vol)?;
        let point = format!("trial-{point}");
        execute(incus(project).args([
            "storage",
            "volume",
            "snapshot",
            "create",
            "--no-expiry",
            &data.pool,
            vol,
            &point,
        ]))?;
        let guid = crate::local::zfs("guid", &format!("{dataset}@snapshot-{point}"))?;
        Ok(Some(Self {
            point,
            dataset,
            guid,
        }))
    }
    pub(super) fn release(self, plan: &StoragePlan, spec: &Spec) -> Result<()> {
        let (p, n) = (&plan.project, &plan.instance);
        healthy(p, n, spec)?;
        spec.check_unbacked_data_owner(p, Some(n))?;
        let data = spec.unbacked_data.as_ref().ok_or("missing data contract")?;
        let vol = &data.source(p)?;
        require(
            storage::dataset(p, &data.pool, vol)? == self.dataset
                && crate::local::zfs("guid", &format!("{}@snapshot-{}", self.dataset, self.point))?
                    == self.guid,
            "data snapshot identity changed",
        )?;
        execute(incus(p).args([
            "storage",
            "volume",
            "snapshot",
            "delete",
            &data.pool,
            vol,
            &self.point,
        ]))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_data_policy() {
        let mut raw = json!({"schema":1,"instance_type":"container","profile":"default","root_size":"8GiB","cpu":"1","memory":"1GiB","nesting":false,"health":[],"volumes":{"persist":{"pool":"fast","size":"1GiB"},"data":{"pool":"bulk","size":"2GiB"}}});
        let parse = |v: &Value| parse_deployment(v.to_string().as_bytes());
        assert!(parse(&raw).is_err());
        raw["volumes"]["data"]["backup"] = json!(true);
        let protected = parse(&raw).unwrap();
        assert!(protected.volumes.contains_key("data") && protected.unbacked_data.is_none());
        raw["volumes"]["data"]["backup"] = json!(false);
        assert!(parse(&raw).is_err());
        raw["volumes"]["data"] = json!({"backup":false,"pool":"fast","source":"app-scratch"});
        let scratch = parse(&raw).unwrap();
        assert_eq!(scratch.volumes.len(), 1);
        scratch.validate_data_request("app").unwrap();
        assert!(scratch.validate_data_request("other").is_err());
        raw["volumes"]["persist-data"] = raw["volumes"]["persist"].clone();
        assert!(parse(&raw).is_err());
    }

    #[test]
    fn fixed_project_and_role() {
        let spec:Spec=serde_json::from_value(json!({"schema":1,"instance_type":"container","profile":"default","root_size":"8GiB","cpu":"1","memory":"1GiB","nesting":false,"unbacked_data":{"pool":"bulk","source":"library"},"health":[],"volumes":{"persist":{"pool":"fast","size":"1GiB"}}})).unwrap();
        let disk = json!({"type":"disk","path":"/data","pool":"bulk","source":"library","readonly":"false"});
        let mut instance = json!({"type":"container","expanded_config":{"user.service.kind":"media-library","user.service.project":"prod","security.privileged":"false","security.nesting":"false"},"devices":{"data":disk},"expanded_devices":{"data":disk}});
        spec.validate_data_device(&instance).unwrap();
        for kind in ["prowlarr", "radarr", "sonarr"] {
            assert!(spec.validate_data_request(kind).is_err());
        }
        instance["expanded_config"]["user.service.project"] = json!("test");
        assert!(spec.validate_data_device(&instance).is_err());
        instance["expanded_config"]["user.service.project"] = json!("prod");
        instance["expanded_devices"]["data"]["dependent"] = json!("true");
        assert!(spec.validate_data_device(&instance).is_err());
    }
}
