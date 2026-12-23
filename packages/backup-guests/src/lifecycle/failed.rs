//! Only isolated writes can expire. Successful clone ancestry and any
//! volume that has ever been promoted are outside this inventory.
use super::*;
use crate::local::{retention_prefix, zfs};

const PREFIX: &str = "user.service.failed-clones-";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    service: String,
    uuid: String,
    members: BTreeMap<String, Member>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Member {
    pool: String,
    guid: u64,
    origin_guid: u64,
}

fn volume(service: &str, role: &str, pool: &str, id: &str) -> Result<String> {
    require(
        name(service)
            && matches!(role, "persist" | "persist-data")
            && matches!(pool, "fast" | "bulk")
            && id
                .parse::<u64>()
                .is_ok_and(|n| n > 0 && n.to_string() == id),
        "invalid failed candidate identity",
    )?;
    Ok(format!("{}-{role}-failed-{id}", retention_prefix(service)))
}

fn inspect(pool: &str, vol: &str, id: &str) -> Result<Member> {
    let path = format!("storage-pools/{pool}/volumes/custom/{vol}");
    let info = query("prod", &path)?;
    let snapshots = query("prod", &format!("{path}/snapshots?recursion=1"))?;
    let ds = storage::dataset("prod", pool, vol)?;
    let origin = zfs("origin", &ds)?;
    require(
        info["name"] == vol
            && info["content_type"] == "filesystem"
            && info
                .get("used_by")
                .is_some_and(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
            && snapshots.as_array().is_some_and(Vec::is_empty)
            && zfs("mounted", &ds)? == "no"
            && origin.ends_with(&format!("@snapshot-pre-upgrade-{id}")),
        "failed candidate is no longer a detached, unmodified clone set",
    )?;
    Ok(Member {
        pool: pool.into(),
        guid: zfs("guid", &ds)?.parse()?,
        origin_guid: zfs("guid", &origin)?.parse()?,
    })
}

pub(super) fn record(record: &Recovery, id: &str) -> Result<()> {
    let service = &record.instance;
    let mut group = Group {
        service: service.clone(),
        uuid: record.source.uuid.clone(),
        members: BTreeMap::new(),
    };
    for (role, v) in &record.volumes {
        let vol = volume(service, role, &v.pool, id)?;
        group
            .members
            .insert(role.clone(), inspect(&v.pool, &vol, id)?);
        eprintln!(
            "{service}  Retaining {}/{vol} until the next verified upgrade",
            v.pool
        );
    }
    set(
        "prod",
        service,
        &[format!("{PREFIX}{id}={}", serde_json::to_string(&group)?)],
    )
}

/// Called under the lifecycle lock only after verified post-rotation capture.
pub fn cleanup(service: &str, identity: &Value) -> Result<()> {
    require(name(service), "invalid service")?;
    let guest = query("prod", &format!("instances/{service}"))?;
    let cfg = &guest["config"];
    for (key, value) in cfg.as_object().ok_or("missing instance config")? {
        let Some(id) = key.strip_prefix(PREFIX) else {
            continue;
        };
        let group: Group = serde_json::from_str(value.as_str().ok_or("invalid failed trial")?)?;
        let committed = cfg["user.service.accepted-trial"]
            .as_str()
            .ok_or("missing accepted trial")?;
        let new = committed
            .strip_prefix("pre-upgrade-")
            .ok_or("invalid accepted trial")?;
        require(
            group.service == service
                && cfg["volatile.uuid"] == group.uuid
                && [
                    "volatile.uuid",
                    "volatile.uuid.generation",
                    "volatile.base_image",
                    "user.service.revision",
                ]
                .iter()
                .all(|&k| cfg[k].is_string() && cfg[k] == identity[k])
                && cfg["user.service.recovery-point"] == committed
                && cfg["user.service.previous-image"] != cfg["volatile.base_image"]
                && cfg["user.service.isolation"].is_null()
                && new.parse::<u64>()? > id.parse::<u64>()?
                && group.members.contains_key("persist"),
            "missing later accepted upgrade of this service",
        )?;
        let mut detached = Vec::new();
        for (role, member) in group.members {
            let pool = &member.pool;
            let vol = volume(service, &role, pool, id)?;
            require(
                inspect(pool, &vol, id)? == member,
                "failed clone or origin replaced",
            )?;
            detached.push((member.pool, vol));
        }
        for (pool, vol) in detached {
            execute(incus("prod").args(["storage", "volume", "delete", &pool, &vol]))?;
            eprintln!("{service}  Released failed clone {pool}/{vol}");
        }
        set("prod", service, &[format!("{key}=")])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_untrusted_volume_components() {
        for (role, pool, id) in [
            ("persist", "other", "1"),
            ("root", "fast", "1"),
            ("persist", "fast", "../1"),
            ("persist", "fast", "01"),
        ] {
            assert!(volume("example", role, pool, id).is_err());
        }
    }
}
