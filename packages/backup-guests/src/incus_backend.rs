use crate::incus_api::{change, query};
use crate::journal::SnapshotIntent;
use crate::snapshot::{InstanceState, SnapshotBackend};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::process::Command;

#[derive(Debug)]
pub struct IncusCli {
    remote: Option<String>,
    project: &'static str,
}

#[derive(Deserialize)]
struct Instance {
    name: String,
    project: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    status: String,
    ephemeral: bool,
    config: BTreeMap<String, String>,
    expanded_devices: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct Volume {
    name: String,
    project: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    content_type: String,
    config: Option<BTreeMap<String, String>>,
    used_by: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Pool {
    name: String,
    driver: String,
    config: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct ListedSnapshot {
    name: String,
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn metadata<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let payload = value.get("metadata").unwrap_or(&value);
    serde_json::from_value(payload.clone()).map_err(|e| e.to_string())
}

impl IncusCli {
    pub fn delete_snapshot(&self, project: &str, volume: &SnapshotIntent) -> Result<(), String> {
        self.check_scope(project)?;
        if !safe_name(&volume.volume) || !safe_name(&volume.snapshot) {
            return Err("unsafe snapshot identity".into());
        }
        if self.remote.is_none() {
            return change(
                "DELETE",
                &format!(
                    "{}/{}?project=prod",
                    self.snapshot_path(volume)?,
                    volume.snapshot
                ),
                None,
            );
        }
        self.run(&[
            "storage",
            "volume",
            "snapshot",
            "delete",
            &self.target(&volume.pool)?,
            &volume.volume,
            &volume.snapshot,
            "--project",
            project,
        ])?;
        Ok(())
    }
    /// The unattended runner can only address the host-local production daemon.
    pub fn production_local() -> Self {
        Self {
            remote: None,
            project: "prod",
        }
    }

    /// Remote access is intentionally limited to the disposable test project.
    pub fn test_remote(remote: &str) -> Result<Self, String> {
        if !safe_name(remote) {
            return Err("invalid test remote name".into());
        }
        Ok(Self {
            remote: Some(remote.into()),
            project: "test",
        })
    }

    fn check_scope(&self, project: &str) -> Result<(), String> {
        if project != self.project {
            return Err(format!("Incus backend is restricted to {}", self.project));
        }
        Ok(())
    }

    fn target(&self, name: &str) -> Result<String, String> {
        if !safe_name(name) {
            return Err("unsafe Incus resource name".into());
        }
        Ok(match &self.remote {
            Some(remote) => format!("{remote}:{name}"),
            None => name.into(),
        })
    }

    fn snapshot_path(&self, v: &SnapshotIntent) -> Result<String, String> {
        if !safe_name(&v.volume) || !safe_name(&v.snapshot) || !safe_name(&v.pool) {
            return Err("unsafe snapshot identity".into());
        }
        Ok(format!(
            "/1.0/storage-pools/{}/volumes/custom/{}/snapshots",
            v.pool, v.volume
        ))
    }

    fn set_state(&self, name: &str, action: &str) -> Result<(), String> {
        let name = self.target(name)?;
        change(
            "PUT",
            &format!("/1.0/instances/{name}/state?project=prod"),
            Some(json!({"action":action,"timeout":120,"force":false,"stateful":false})),
        )
    }

    fn run(&self, arguments: &[&str]) -> Result<Vec<u8>, String> {
        let mut command = Command::new("incus");
        if self.remote.is_none() {
            command.arg("--force-local");
        }
        let result = command
            .args(arguments)
            .output()
            .map_err(|e| format!("cannot execute incus: {e}"))?;
        if !result.status.success() {
            return Err(format!(
                "incus {} failed: {}",
                arguments.first().copied().unwrap_or(""),
                String::from_utf8_lossy(&result.stderr).trim()
            ));
        }
        Ok(result.stdout)
    }

    fn query<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let target = match &self.remote {
            Some(remote) => format!("{remote}:{path}"),
            None => return query(path),
        };
        metadata(&self.run(&["query", &target])?)
    }

    fn instance_details(&self, project: &str, name: &str) -> Result<Instance, String> {
        self.check_scope(project)?;
        if !safe_name(name) {
            return Err("unsafe instance name".into());
        }
        self.query(&format!("/1.0/instances/{name}?project={project}"))
    }

    fn volume_details(&self, project: &str, volume: &SnapshotIntent) -> Result<Volume, String> {
        self.check_scope(project)?;
        if !safe_name(&volume.pool) || !safe_name(&volume.volume) {
            return Err("unsafe volume identity".into());
        }
        self.query(&format!(
            "/1.0/storage-pools/{}/volumes/custom/{}?project={project}",
            volume.pool, volume.volume
        ))
    }

    fn pool_details(&self, pool: &str) -> Result<Pool, String> {
        if !safe_name(pool) {
            return Err("unsafe pool name".into());
        }
        self.query(&format!("/1.0/storage-pools/{pool}"))
    }

    fn volume_is_exclusive(
        &self,
        project: &str,
        name: &str,
        intent: &SnapshotIntent,
    ) -> Result<bool, String> {
        let instance = self.instance_details(project, name)?;
        let expected_path = if intent.volume == format!("{name}-persist") {
            "/persist"
        } else if intent.volume == format!("{name}-data") {
            "/data"
        } else if intent.volume == format!("{name}-persist-data") {
            "/persist-data"
        } else {
            return Ok(false);
        };
        if instance.name != name || instance.project.as_deref() != Some(project) {
            return Ok(false);
        }
        let matched: Vec<_> = instance
            .expanded_devices
            .values()
            .filter(|device| device.get("path").map(String::as_str) == Some(expected_path))
            .collect();
        if matched.len() != 1 {
            return Ok(false);
        }
        let device = matched[0];
        if device.get("type").map(String::as_str) != Some("disk")
            || device.get("pool").map(String::as_str) != Some(intent.pool.as_str())
            || device.get("source").map(String::as_str) != Some(intent.volume.as_str())
            || device.get("dependent").map(String::as_str) == Some("true")
            || (instance.kind == "virtual-machine"
                && device.get("io.bus").map(String::as_str) != Some("virtiofs"))
        {
            return Ok(false);
        }
        let details = self.volume_details(project, intent)?;
        let pool = self.pool_details(&intent.pool)?;
        let expected_owner = format!("/1.0/instances/{name}?project={project}");
        let owners = details.used_by.as_deref().unwrap_or(&[]);
        let volume_config = details.config.as_ref().ok_or("volume config unavailable")?;
        // Restricted test tokens may see the ZFS driver but not pool config.
        // Host-local production execution must still see and check inheritance.
        let empty = BTreeMap::new();
        let pool_config = match pool.config.as_ref() {
            Some(config) => config,
            None if self.project == "test" => &empty,
            None => return Err("pool config unavailable".into()),
        };
        let block_mode = volume_config
            .get("zfs.block_mode")
            .map(String::as_str)
            .or_else(|| pool_config.get("volume.zfs.block_mode").map(String::as_str));
        Ok(details.name == intent.volume
            && details.project.as_deref() == Some(project)
            && details.kind == "custom"
            && details.content_type == "filesystem"
            && pool.name == intent.pool
            && pool.driver == "zfs"
            && !matches!(block_mode, Some("true" | "yes" | "1"))
            && owners == [expected_owner])
    }
}

impl SnapshotBackend for IncusCli {
    fn instance(&self, project: &str, name: &str) -> Result<InstanceState, String> {
        let details = self.instance_details(project, name)?;
        if details.name != name || details.project.as_deref() != Some(project) {
            return Err("instance project or name changed".into());
        }
        let id = details
            .config
            .get("volatile.uuid")
            .cloned()
            .ok_or("instance UUID unavailable")?;
        Ok(InstanceState {
            id,
            kind: details.kind,
            status: details.status,
            ephemeral: details.ephemeral,
        })
    }

    fn volume_attached(
        &self,
        project: &str,
        name: &str,
        volume: &SnapshotIntent,
    ) -> Result<bool, String> {
        self.check_scope(project)?;
        self.volume_is_exclusive(project, name, volume)
    }

    fn snapshot_exists(&self, project: &str, volume: &SnapshotIntent) -> Result<bool, String> {
        self.check_scope(project)?;
        let snapshots: Vec<ListedSnapshot> = if self.remote.is_none() {
            query(&format!(
                "{}?project=prod&recursion=1",
                self.snapshot_path(volume)?
            ))?
        } else {
            metadata(&self.run(&[
                "storage",
                "volume",
                "snapshot",
                "list",
                &self.target(&volume.pool)?,
                &volume.volume,
                "--format=json",
                "--project",
                project,
            ])?)?
        };
        let expected = format!("{}/{}", volume.volume, volume.snapshot);
        Ok(snapshots
            .iter()
            .any(|entry| entry.name == expected || entry.name == volume.snapshot))
    }

    fn stop_gracefully(&self, project: &str, name: &str) -> Result<(), String> {
        self.check_scope(project)?;
        if self.remote.is_none() {
            return self.set_state(name, "stop");
        }
        self.run(&[
            "stop",
            &self.target(name)?,
            "--timeout",
            "120",
            "--project",
            project,
        ])?;
        Ok(())
    }

    fn create_snapshot(&self, project: &str, volume: &SnapshotIntent) -> Result<(), String> {
        self.check_scope(project)?;
        if self.remote.is_none() {
            return change(
                "POST",
                &format!("{}?project=prod", self.snapshot_path(volume)?),
                Some(json!({"name":volume.snapshot,"expires_at":"0001-01-01T00:00:00Z"})),
            );
        }
        self.run(&[
            "storage",
            "volume",
            "snapshot",
            "create",
            &self.target(&volume.pool)?,
            &volume.volume,
            &volume.snapshot,
            "--no-expiry",
            "--project",
            project,
        ])?;
        Ok(())
    }

    fn start(&self, project: &str, name: &str) -> Result<(), String> {
        self.check_scope(project)?;
        if self.remote.is_none() {
            return self.set_state(name, "start");
        }
        self.run(&["start", &self.target(name)?, "--project", project])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_is_test_only_and_names_are_restricted() {
        let remote = IncusCli::test_remote("lab-test").unwrap();
        assert!(remote.check_scope("prod").is_err());
        assert!(remote.target("../other").is_err());
        assert!(IncusCli::test_remote("lab-test:prod").is_err());
        assert!(IncusCli::production_local().check_scope("test").is_err());
    }
}
