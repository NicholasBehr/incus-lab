//! The library is an external dependency. Never take a path from an archive.
use super::*;

fn source(project: &str) -> Result<&'static str> {
    match project {
        "prod" => Ok("library"),
        "test" => Ok("mc-library"),
        _ => Err("unknown library project".into()),
    }
}

impl Spec {
    pub(super) fn validate_library_request(&self, kind: &str) -> Result<()> {
        require(
            self.media_library == (kind == "media-sync")
                && (!self.media_library || (self.instance_type == "container" && !self.nesting)),
            "exclusive library requires a designated media container without nesting",
        )
    }

    pub fn check_library(&self, project: &str) -> Result<()> {
        if !self.media_library {
            return Ok(());
        }
        let volume = query(
            project,
            &format!("storage-pools/bulk/volumes/custom/{}", source(project)?),
        )?;
        require(
            query(project, "storage-pools/bulk")?["driver"] == "zfs"
                && volume["type"] == "custom"
                && volume["content_type"] == "filesystem"
                && ["zfs.block_mode", "security.shifted"]
                    .iter()
                    .all(|key| volume["config"][key].is_null() || volume["config"][key] == "false"),
            "initialize the independent bulk library filesystem before deployment",
        )
    }

    pub fn check_library_owner(&self, project: &str, owner: Option<&str>) -> Result<()> {
        if !self.media_library {
            return Ok(());
        }
        let volume = query(
            project,
            &format!("storage-pools/bulk/volumes/custom/{}", source(project)?),
        )?;
        let users = volume["used_by"]
            .as_array()
            .ok_or("missing library attachments")?;
        require(
            users.iter().all(|u| {
                owner.is_some_and(|name| u == &format!("/1.0/instances/{name}?project={project}"))
            }),
            "library already attached to another instance",
        )
    }

    pub fn attach_library(&self, project: &str, name: &str) -> Result<()> {
        if self.media_library {
            self.check_library_owner(project, None)?;
            execute(incus(project).args([
                "config",
                "device",
                "add",
                name,
                "data",
                "disk",
                "pool=bulk",
                &format!("source={}", source(project)?),
                "path=/data",
                "readonly=false",
            ]))?;
        }
        Ok(())
    }

    pub(super) fn validate_library_device(&self, instance: &Value) -> Result<()> {
        if !self.media_library {
            return Ok(());
        }
        let cfg = &instance["expanded_config"];
        self.validate_library_request(cfg["user.service.kind"].as_str().unwrap_or_default())?;
        let project = cfg["user.service.project"].as_str().unwrap_or_default();
        let disk = json!({"type":"disk","path":"/data","pool":"bulk","source":source(project)?,"readonly":"false"});
        require(
            instance["type"] == "container"
                && cfg["security.privileged"] == "false"
                && cfg["security.nesting"] == "false"
                && instance["devices"]["data"] == disk
                && instance["expanded_devices"]["data"] == disk,
            "unexpected library device or privileges",
        )
    }
}

// Separate from Recovery.volumes: never archive or automatically roll back
// external bytes. The isolated worker has /data masked. Leave the snapshot
// for inspection on interrupted or unhealthy upgrades.
pub(super) struct LibrarySnapshot {
    point: String,
    dataset: String,
    guid: String,
}
impl LibrarySnapshot {
    pub(super) fn capture(spec: &Spec, plan: &StoragePlan, point: &str) -> Result<Option<Self>> {
        if !spec.media_library {
            return Ok(None);
        }
        let project = &plan.project;
        let vol = source(project)?;
        spec.check_library_owner(project, Some(&plan.instance))?;
        let dataset = storage::dataset(project, "bulk", vol)?;
        let point = format!("trial-{point}");
        execute(incus(project).args([
            "storage",
            "volume",
            "snapshot",
            "create",
            "--no-expiry",
            "bulk",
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
        spec.check_library_owner(p, Some(n))?;
        let vol = source(p)?;
        require(
            storage::dataset(p, "bulk", vol)? == self.dataset
                && crate::local::zfs("guid", &format!("{}@snapshot-{}", self.dataset, self.point))?
                    == self.guid,
            "library snapshot identity changed",
        )?;
        execute(incus(p).args([
            "storage",
            "volume",
            "snapshot",
            "delete",
            "bulk",
            vol,
            &self.point,
        ]))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_project_and_role() {
        let spec:Spec=serde_json::from_value(json!({"schema":1,"instance_type":"container","profile":"default","root_size":"8GiB","cpu":"1","memory":"1GiB","nesting":false,"media_library":true,"health":[],"volumes":{}})).unwrap();
        let disk = json!({"type":"disk","path":"/data","pool":"bulk","source":"library","readonly":"false"});
        let mut instance = json!({"type":"container","expanded_config":{"user.service.kind":"media-sync","user.service.project":"prod","security.privileged":"false","security.nesting":"false"},"devices":{"data":disk},"expanded_devices":{"data":disk}});
        spec.validate_library_device(&instance).unwrap();
        for kind in ["prowlarr", "radarr", "sonarr"] {
            assert!(spec.validate_library_request(kind).is_err());
        }
        instance["expanded_config"]["user.service.project"] = json!("test");
        assert!(spec.validate_library_device(&instance).is_err());
        instance["expanded_config"]["user.service.project"] = json!("prod");
        instance["expanded_devices"]["data"]["dependent"] = json!("true");
        assert!(spec.validate_library_device(&instance).is_err());
    }
}
