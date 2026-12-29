//! Only remove unchanged, unreferenced factory profiles after Recyclarr sync.
//! Snapshots from fresh pinned managers share one ordered item tree per app.
//! Unknown fields, quality order or size changes intentionally prevent removal.
use super::*;

fn defaults(role: &str) -> Result<Vec<Value>> {
    let snapshot: Value = serde_json::from_str(match role {
        "radarr" => include_str!("radarr.json"),
        "sonarr" => include_str!("sonarr.json"),
        _ => return Err("unexpected profile manager".into()),
    })?;
    let mut profiles = snapshot["profiles"].as_array().unwrap().clone();
    for p in &mut profiles {
        let enabled = p.as_object_mut().unwrap().remove("enabled").unwrap();
        p["items"] = snapshot["items"].clone();
        for item in p["items"].as_array_mut().unwrap() {
            let id = item.get("id").unwrap_or(&item["quality"]["id"]);
            let allowed = json!(enabled.as_array().unwrap().contains(id));
            item["allowed"] = allowed.clone();
            for child in item["items"].as_array_mut().unwrap() {
                child["allowed"] = allowed.clone();
            }
        }
    }
    Ok(profiles)
}

fn unchanged(mut profile: Value, factory: &[Value]) -> bool {
    // The API adds every newly synced custom format to all profiles at score 0.
    if let Some(items) = profile["formatItems"].as_array_mut() {
        items.retain(|f| f["score"] != 0);
    }
    factory.contains(&profile)
}

pub(super) fn ready(role: &str, profiles: &[Value]) -> bool {
    let required = if role == "radarr" {
        ["HD Bluray + WEB", "UHD Bluray + WEB"]
    } else {
        ["WEB-1080p", "WEB-2160p"]
    };
    required.iter().all(|name| {
        profiles.iter().any(|p| {
            p["name"] == *name
                && p["upgradeAllowed"] == true
                && p["formatItems"].as_array().is_some_and(|items| {
                    items
                        .iter()
                        .any(|i| i["score"].as_i64().is_some_and(|s| s > 0))
                })
        })
    })
}

fn candidates(role: &str, profiles: Vec<Value>) -> Result<Vec<u64>> {
    let factory = defaults(role)?;
    if !ready(role, &profiles) {
        return Ok(vec![]);
    }
    Ok(profiles
        .into_iter()
        .filter_map(|p| {
            let id = p["id"].as_u64()?;
            unchanged(p, &factory).then_some(id)
        })
        .collect())
}

pub(super) fn unused(app: &App, profiles: Vec<Value>) -> Result<Vec<u64>> {
    let role = app.role;
    let mut ids = candidates(role, profiles)?;
    if ids.is_empty() {
        return Ok(ids);
    }
    let resources: &[&str] = if role == "radarr" {
        &["movie", "collection", "importlist"]
    } else {
        &["series", "importlist"]
    };
    for resource in resources {
        for item in app.list(resource)? {
            let used = item["qualityProfileId"]
                .as_u64()
                .ok_or("unknown profile reference")?;
            ids.retain(|id| *id != used);
        }
    }
    Ok(ids)
}

pub(super) fn prune(app: &App, ids: Vec<u64>) -> Result<()> {
    let role = app.role;
    let factory = defaults(role)?;
    for id in ids {
        let path = format!("qualityprofile/{id}");
        let current = app.call("GET", &path, &Value::Null)?;
        if current["id"] == id && unchanged(current, &factory) {
            // The manager also checks references at deletion time. Never reassign titles.
            app.call("DELETE", &path, &Value::Null)?;
            eprintln!("{role} removed unused factory profile {id}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_customizations_and_wait_for_both_profiles() {
        for (role, names) in [
            ("radarr", ["HD Bluray + WEB", "UHD Bluray + WEB"]),
            ("sonarr", ["WEB-1080p", "WEB-2160p"]),
        ] {
            let mut p = defaults(role).unwrap();
            p[0]["formatItems"] = json!([{"score":0}]);
            p[1]["formatItems"] = json!([{"score":10}]);
            p[2]["items"][0]["allowed"] = json!(true);
            p[3]["name"] = json!("custom");
            p[4]["id"] = json!(42);
            for name in names {
                assert!(candidates(role, p.clone()).unwrap().is_empty());
                p.push(json!({"name":name,"upgradeAllowed":true,"formatItems":[{"score":1}]}));
            }
            assert_eq!(candidates(role, p).unwrap(), vec![1, 6]);
        }
    }
}
