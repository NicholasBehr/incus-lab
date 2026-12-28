//! Managed lifecycle snapshots use Incus descriptions; Borg and ZFS remain the
//! authorities for retention and dependencies. No separate snapshot database.
use crate::archive::Manifest;
use crate::incus_backend::IncusCli;
use crate::journal::{Journal, Phase, SnapshotIntent};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Command;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BackupSource {
    pub uuid: String,
    pub generation: String,
    pub image: String,
    pub revision: String,
}
impl BackupSource {
    pub fn read(instance: &Value) -> Result<Self, String> {
        let config = &instance["config"];
        let required = |key: &str| -> Result<String, String> {
            Ok(config[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("missing current root identity")?
                .into())
        };
        Ok(Self {
            uuid: required("volatile.uuid")?,
            generation: required("volatile.uuid.generation")?,
            image: required("volatile.base_image")?,
            revision: required("user.service.revision")?,
        })
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    pub pool: String,
    pub size: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    pub schema: u32,
    pub point: String,
    pub project: String,
    pub instance: String,
    pub source: BackupSource,
    pub volumes: BTreeMap<String, Volume>,
    pub backup: Option<String>,
}

fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}
pub fn rolling_point(point: &str) -> bool {
    point
        .strip_prefix("backup-guests-")
        .and_then(|p| p.split_once('-'))
        .is_some_and(|(n, pid)| {
            n.parse::<u128>().is_ok() && pid.parse::<u32>().is_ok() && safe_name(point)
        })
}
pub fn lifecycle_point(point: &str) -> bool {
    safe_name(point) && (point.starts_with("pre-upgrade-") || point.starts_with("pre-rollback-"))
}
// Incus limits volume names to 64 bytes. Reserve space for the longest
// role, "-retained-" and the full nanosecond operation ID.
pub(crate) fn retention_prefix(instance: &str) -> &str {
    &instance[..instance.floor_char_boundary(22)]
}

impl Recovery {
    fn role(&self, project: &str, volume: &str, point: &str) -> Result<&str, String> {
        if self.schema != 1
            || self.project != project
            || !safe_name(&self.instance)
            || !lifecycle_point(point)
            || self.point != point
            || self.source.uuid.is_empty()
            || !crate::recovery::fingerprint(&self.source.image)
            || self
                .backup
                .as_ref()
                .is_some_and(|p| !safe_name(p) || !p.starts_with("backup-guests-"))
            || !self.volumes.contains_key("persist")
            || !(1..=2).contains(&self.volumes.len())
        {
            return Err("invalid local recovery identity".into());
        }
        let mut matched = None;
        for (role, layout) in &self.volumes {
            if !matches!(role.as_str(), "persist" | "persist-data" | "data")
                || !matches!(layout.pool.as_str(), "fast" | "bulk")
                || (role == "persist" && layout.pool != "fast")
                || layout.size.is_empty()
            {
                return Err("invalid local recovery volume layout".into());
            }
            let canonical = format!("{}-{role}", self.instance);
            // Borg recovery retains a fenced instance named PREFIX-rNANOS
            // and attaches its old volumes as PREFIX-rNANOS-ROLE.
            let retained_instance =
                format!("{}-r", self.instance.chars().take(30).collect::<String>());
            let archived_original = volume
                .strip_prefix(&retained_instance)
                .and_then(|suffix| suffix.strip_suffix(&format!("-{role}")))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
            let prefix = retention_prefix(&self.instance);
            if volume == canonical
                || (role == "persist-data" && volume == format!("{}-data", self.instance))
                || volume.starts_with(&format!("{prefix}-{role}-retained-"))
                || volume.starts_with(&format!("{prefix}-{role}-restore-"))
                || archived_original
                || volume.starts_with(&format!("{canonical}-retained-"))
                || volume.starts_with(&format!("{canonical}-restore-"))
            {
                matched = Some(role.as_str());
            }
        }
        matched.ok_or_else(|| "snapshot description does not own this volume".into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSnapshot {
    pub intent: SnapshotIntent,
    pub record: Option<Recovery>,
    pub instance: String,
    pub backup: Option<String>,
    pub dataset: String,
    pub guid: String,
    pub blockers: String,
}
impl LocalSnapshot {
    /// Exact host/service/point binding; a similarly named service cannot retain
    /// another service's snapshots. Point names are unique within the host.
    pub fn retained(&self, host: &str, manifests: &[Manifest]) -> bool {
        self.backup.as_ref().is_some_and(|point| {
            manifests.iter().any(|m| {
                m.host == host
                    && m.project == "prod"
                    && m.instance == self.instance
                    && m.recovery_point == *point
            })
        })
    }
}
fn command(program: &str, args: &[&str]) -> Result<String, String> {
    let result = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    String::from_utf8(result.stdout).map_err(|e| e.to_string())
}
use crate::incus_api::query;
fn array(value: &Value) -> Result<&Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| "invalid Incus snapshot inventory".into())
}
pub(crate) fn zfs(property: &str, dataset: &str) -> Result<String, String> {
    Ok(
        command("zfs", &["get", "-Hp", "-o", "value", property, dataset])?
            .trim()
            .into(),
    )
}

/// Maintenance inventory intentionally includes unattached retained volumes.
/// This is separate from backup discovery, which must never capture them.
pub fn snapshots(
    project: &str,
    journals: Option<&[Journal]>,
) -> Result<Vec<LocalSnapshot>, String> {
    if !matches!(project, "prod" | "test") {
        return Err("invalid local snapshot project".into());
    }
    let mut snapshots = Vec::new();
    for pool in array(&query("/1.0/storage-pools?recursion=1")?)? {
        let pool_name = pool["name"].as_str().ok_or("pool name missing")?;
        if !matches!(pool_name, "fast" | "bulk") {
            continue;
        }
        if pool["driver"] != "zfs" {
            return Err("service pool must use ZFS".into());
        }
        let base = pool["config"]["zfs.pool_name"]
            .as_str()
            .or_else(|| pool["config"]["source"].as_str())
            .ok_or("ZFS pool dataset missing")?;
        if !base.split('/').all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        }) {
            return Err("unsafe ZFS pool dataset".into());
        }
        for volume in array(&query(&format!(
            "/1.0/storage-pools/{pool_name}/volumes/custom?project={project}&recursion=1"
        ))?)? {
            let name = volume["name"].as_str().ok_or("volume name missing")?;
            if !safe_name(name)
                || volume["project"] != project
                || volume["content_type"] != "filesystem"
            {
                continue;
            }
            let canonical = name.ends_with("-persist")
                || name.ends_with("-data")
                || name.contains("-persist-retained-")
                || name.contains("-data-retained-")
                || name.contains("-persist-restore-")
                || name.contains("-data-restore-");
            if !canonical {
                continue;
            }
            if volume["config"]["zfs.block_mode"] == "true"
                || pool["config"]["volume.zfs.block_mode"] == "true"
            {
                return Err("block-mode service volume refused".into());
            }
            for snapshot in array(&query(&format!("/1.0/storage-pools/{pool_name}/volumes/custom/{name}/snapshots?project={project}&recursion=1"))?)? {
                let full_name = snapshot["name"].as_str().ok_or("snapshot name missing")?;
                let point = full_name.rsplit('/').next().ok_or("snapshot name missing")?;
                let (record, instance, backup) = if lifecycle_point(point) {
                    let record: Recovery = serde_json::from_str(snapshot["description"].as_str().ok_or("local snapshot description missing")?)
                        .map_err(|e| format!("invalid managed snapshot {name}/{point}: {e}"))?;
                    record.role(project, name, point)?;
                    (Some(record.clone()), record.instance, record.backup)
                } else if point.starts_with("backup-guests-") {
                    if let Some(journals) = journals {
                        // Signed capture sets have a separate, GUID-checked
                        // eviction path. A restore may have renamed the volume
                        // and left a dependent clone on the original dataset.
                        // Missing local metadata never permits generic pruning.
                        if journals.iter().any(|j| j.project == project
                            && j.binding.is_some()
                            && j.phase == Phase::Cleaned
                            && j.recovery_point == point)
                        {
                            continue;
                        }
                        let matching: Vec<_> = journals.iter().filter(|j| j.project == project
                            && matches!(j.phase, Phase::Cleaned | Phase::Abandoned)
                            && j.snapshots.iter().any(|s| s.pool == pool_name && s.volume == name && s.snapshot == point)).collect();
                        if matching.len() != 1 {
                            return Err(format!("unreconciled capture snapshot {name}/{point}; inspect its journal before pruning"));
                        }
                        let j = matching[0];
                        (None, j.instance.clone(), Some(j.recovery_point.clone()))
                    } else {
                        let Some(instance) = name.strip_suffix("-persist-data").or_else(||name.strip_suffix("-data"))
                            .or_else(|| name.strip_suffix("-persist")) else { continue };
                        let Ok(record) = crate::rolling::read(instance, point) else { continue };
                        if project != "prod" || !record.manifest.volumes.iter()
                            .any(|v| v.source == name && v.pool == pool_name) {
                            continue;
                        }
                        (Some(record.recovery), instance.into(), Some(point.into()))
                    }
                } else { continue; };
                let dataset = format!("{base}/custom/{project}_{name}@snapshot-{point}");
                if zfs("type", &dataset)? != "snapshot" { return Err("managed snapshot is not a ZFS filesystem snapshot".into()); }
                let clones = zfs("clones", &dataset)?;
                let holds = zfs("userrefs", &dataset)?;
                let deferred = zfs("defer_destroy", &dataset)?;
                let blockers = if clones != "-" || holds != "0" || deferred != "off" {
                    format!("ZFS dependencies: clones={clones}, holds={holds}, defer_destroy={deferred}")
                } else { String::new() };
                snapshots.push(LocalSnapshot { intent: SnapshotIntent { pool: pool_name.into(), volume: name.into(), snapshot: point.into() },
                    record, instance, backup, guid: zfs("guid", &dataset)?, dataset, blockers });
            }
        }
    }
    Ok(snapshots)
}

/// Re-read native identity immediately before deletion; Incus performs deletion
/// without force or recursive clone destruction. The caller holds JournalStore.
pub fn prune(
    host: &str,
    snapshots: &[LocalSnapshot],
    retained: &[Manifest],
    dry_run: bool,
) -> Result<(), String> {
    for snapshot in snapshots {
        let intent = &snapshot.intent;
        let label = format!(
            "prod/{}/{} {}/{}",
            snapshot.instance, intent.snapshot, intent.pool, intent.volume
        );
        if snapshot.retained(host, retained) {
            println!("kept local snapshot {label}: retained in Borg");
            continue;
        }
        if !snapshot.blockers.is_empty() {
            println!("kept local snapshot {label}: {}", snapshot.blockers);
            continue;
        }
        if dry_run {
            println!("would prune local snapshot {label}");
            continue;
        }
        if zfs("guid", &snapshot.dataset)? != snapshot.guid {
            return Err(format!("local snapshot identity changed: {label}"));
        }
        IncusCli::production_local().delete_snapshot("prod", intent)?;
        println!("pruned local snapshot {label}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn recovery() -> Recovery {
        Recovery {
            schema: 1,
            project: "prod".into(),
            instance: "app".into(),
            point: "pre-upgrade-100".into(),
            source: BackupSource {
                uuid: "uuid".into(),
                generation: "generation".into(),
                image: "a".repeat(64),
                revision: "b".repeat(40),
            },
            volumes: BTreeMap::from([
                (
                    "persist".into(),
                    Volume {
                        pool: "fast".into(),
                        size: "1GiB".into(),
                    },
                ),
                (
                    "persist-data".into(),
                    Volume {
                        pool: "bulk".into(),
                        size: "2TiB".into(),
                    },
                ),
            ]),
            backup: Some("backup-guests-100-1".into()),
        }
    }
    #[test]
    fn managed_metadata_is_scoped_to_project_service_roles_and_copies() {
        let record = recovery();
        for (volume, role) in [
            ("app-persist", "persist"),
            ("app-persist-data", "persist-data"),
            ("app-persist-data-retained-123", "persist-data"),
            ("app-r123-persist-data", "persist-data"),
        ] {
            assert_eq!(record.role("prod", volume, &record.point).unwrap(), role);
        }
        for (project, volume, point) in [
            ("test", "app-persist", "pre-upgrade-100"),
            ("prod", "other-persist", "pre-upgrade-100"),
            ("prod", "app-rwrong-persist", "pre-upgrade-100"),
            ("prod", "app-persist", "manual"),
            ("prod", "app-persist", "pre-upgrade-101"),
        ] {
            assert!(record.role(project, volume, point).is_err());
        }
        let mut invalid = record.clone();
        invalid.volumes.get_mut("persist").unwrap().pool = "bulk".into();
        assert!(invalid.role("prod", "app-persist", &invalid.point).is_err());
        invalid = record.clone();
        invalid.volumes.insert(
            "external".into(),
            Volume {
                pool: "fast".into(),
                size: "1GiB".into(),
            },
        );
        assert!(invalid.role("prod", "app-persist", &invalid.point).is_err());
    }
}
