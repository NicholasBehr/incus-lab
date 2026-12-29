//! Recyclarr owns guide templates and scores. Only change native settings
//! outside its sync, and only after the manager exposes the expected guide data.
use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Audit,
    Plan,
    Apply,
}

fn mode(args: &[String]) -> Result<Mode> {
    match args {
        [a] if a == "audit" => Ok(Mode::Audit),
        [a] if a == "reconcile" => Ok(Mode::Apply),
        [a, b] if a == "reconcile" && b == "--plan" => Ok(Mode::Plan),
        _ => Err("usage: media-policy audit | reconcile [--plan]".into()),
    }
}

fn naming_ready(role: &str, v: &Value) -> bool {
    let has = |key: &str, token: &str| v[key].as_str().is_some_and(|s| s.contains(token));
    if role == "radarr" {
        v["renameMovies"] == true
            && has("movieFolderFormat", "[tmdbid-{TmdbId}]")
            && has("standardMovieFormat", "[tmdbid-{TmdbId}]")
    } else {
        v["renameEpisodes"] == true
            && has("seriesFolderFormat", "[tvdbid-{TvdbId}]")
            && has("seasonFolderFormat", "{season:00}")
    }
}

fn settings(role: &str) -> Value {
    let mut v = json!({
        "downloadPropersAndRepacks":"doNotPrefer",
        "enableMediaInfo":true,
        "copyUsingHardlinks":true,
        "skipFreeSpaceCheckWhenImporting":false,
        "importExtraFiles":false,
        "recycleBin":""
    });
    if role == "radarr" {
        v["autoUnmonitorPreviouslyDownloadedMovies"] = json!(false);
        v["createEmptyMovieFolders"] = json!(false);
    } else {
        v["autoUnmonitorPreviouslyDownloadedEpisodes"] = json!(false);
        v["createEmptySeriesFolders"] = json!(false);
        v["skipFreeSpaceCheckWhenGrabbing"] = json!(false);
    }
    v
}

// Preserve unknown settings, and refuse incompatible API schemas before writing.
fn patch(doc: &mut Value, desired: &Value) -> Result<Vec<String>> {
    check(doc["id"].as_u64().is_some(), "missing settings id")?;
    let mut changed = vec![];
    for (key, want) in desired.as_object().ok_or("invalid policy")? {
        let old = &mut doc[key];
        check(
            (old.is_boolean() && want.is_boolean()) || (old.is_string() && want.is_string()),
            "incompatible settings schema",
        )?;
        if old != want {
            changed.push(key.clone());
            *old = want.clone();
        }
    }
    Ok(changed)
}

fn inspect(app: &App, mode: Mode) -> Result<bool> {
    let role = app.role;
    let profiles = app.list("qualityprofile")?;
    let naming = app.call("GET", "config/naming", &Value::Null)?;
    let mut ready = true;
    for (name, ok) in [
        ("scored upgrade profiles", profiles::ready(role, &profiles)),
        ("guide naming and provider IDs", naming_ready(role, &naming)),
    ] {
        println!(
            "{role} {} {name}",
            if ok {
                "PASS"
            } else {
                "BLOCKED: run Recyclarr sync for"
            }
        );
        ready &= ok;
    }
    if !ready {
        return Ok(false);
    }
    let ids = profiles::unused(app, profiles)?;
    let mut changes = vec![];
    for (path, mut doc, want) in [
        (
            "config/mediamanagement",
            app.call("GET", "config/mediamanagement", &Value::Null)?,
            settings(role),
        ),
        (
            "config/naming",
            naming,
            json!({"replaceIllegalCharacters":false}),
        ),
        (
            "config/downloadclient",
            app.call("GET", "config/downloadclient", &Value::Null)?,
            json!({"enableCompletedDownloadHandling":true}),
        ),
    ] {
        let fields = patch(&mut doc, &want)?;
        if fields.is_empty() {
            println!("{role} PASS {path}");
        } else {
            for field in fields {
                println!("{role} DRIFT {path} {field} -> {}", want[&field]);
            }
            changes.push((path, doc));
        }
    }
    if role == "sonarr" {
        println!("sonarr EXCEPTION keep deleted episodes monitored for network storage");
    }
    if !ids.is_empty() {
        println!("{role} DRIFT remove unused factory profiles {ids:?}");
    }
    if changes.is_empty() && ids.is_empty() {
        return Ok(true);
    }
    if mode != Mode::Apply {
        return Ok(mode == Mode::Plan);
    }
    for (path, doc) in changes {
        app.upsert(path, &doc)?;
    }
    profiles::prune(app, ids)?;
    inspect(app, Mode::Audit)
}

fn manager(secrets: &Value, role: &str, mode: Mode) -> Result<bool> {
    let prefix = role.to_uppercase();
    let host = string(secrets, &format!("{prefix}_URL"))?
        .strip_prefix("https://")
        .ok_or("HTTPS required")?;
    let token = string(secrets, &format!("{prefix}_API_KEY"))?;
    let (origin, key) = enroll::manager(&json!({(role):host,(format!("{role}_key")):token}), role)?;
    let app = App {
        role,
        key: &key,
        remote: Some(&origin),
    };
    if app.call("GET", "system/status", &Value::Null).is_err() {
        println!("{role} UNREACHABLE check HTTPS and enrollment");
        return Ok(false);
    }
    inspect(&app, mode)
}

pub(crate) fn run(args: &[String]) -> Result<()> {
    let mode = mode(args)?;
    let secrets: Value = serde_json::from_slice(&fs::read("/persist/recyclarr/secrets.yml")?)?;
    let mut clean = true;
    for role in ["radarr", "sonarr"] {
        match manager(&secrets, role, mode) {
            Ok(ok) => clean &= ok,
            Err(e) => {
                println!("{role} BLOCKED {e}");
                clean = false;
            }
        }
    }
    check(clean, "media policy needs attention")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_is_explicit_and_cannot_apply_on_typos() {
        assert!(mode(&["reconcile".into(), "--plan".into()]).unwrap() == Mode::Plan);
        assert!(mode(&["reconcile".into(), "--plna".into()]).is_err());
        assert!(mode(&[]).is_err());
    }
    #[test]
    fn preserve_unmanaged_settings_and_reject_bad_schema() {
        for role in ["radarr", "sonarr"] {
            let want = settings(role);
            let mut doc = want.clone();
            doc["id"] = json!(1);
            doc["minimumFreeSpaceWhenImporting"] = json!(500);
            doc["enableMediaInfo"] = json!(false);
            assert_eq!(patch(&mut doc, &want).unwrap(), ["enableMediaInfo"]);
            assert_eq!(doc["minimumFreeSpaceWhenImporting"], 500);
            assert!(patch(&mut doc, &want).unwrap().is_empty());
            doc["enableMediaInfo"] = Value::Null;
            assert!(patch(&mut doc, &want).is_err());
        }
    }
}
