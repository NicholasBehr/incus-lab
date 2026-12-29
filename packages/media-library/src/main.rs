mod api;
mod enroll;
mod links;
mod transfer;
use api::qb;
use serde_json::{json, Value};
use std::{
    env, fs,
    path::Path,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn check(value: bool, msg: &'static str) -> Result<()> {
    if value {
        Ok(())
    } else {
        Err(msg.into())
    }
}
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing string".into())
}
fn string_hash(v: &Value) -> Result<&str> {
    let h = v.as_str().ok_or("missing infohash")?;
    check(
        h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected v1 hash",
    )?;
    Ok(h)
}
fn save(path: &Path, data: &Value) -> Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec(data)?)?;
    fs::File::open(&temp)?.sync_all()?;
    fs::rename(temp, path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

const STATES: [&str; 4] = [
    "sync-active",
    "sync-complete",
    "sync-imported",
    "sync-error",
];
const FULFILLED: &str = "hnr-fulfilled";
fn tags(c: &Value, h: &str, add: bool, value: &str) -> Result<()> {
    qb(
        c,
        if add {
            "torrents/addTags"
        } else {
            "torrents/removeTags"
        },
        &[("hashes", h), ("tags", value)],
    )?;
    Ok(())
}
fn status(c: &Value, h: &str, value: &str) -> Result<()> {
    tags(c, h, true, value)?;
    tags(
        c,
        h,
        false,
        &STATES
            .iter()
            .copied()
            .filter(|s| *s != value)
            .collect::<Vec<_>>()
            .join(","),
    )
}
// Local qBittorrent counters only. Import status has its own independent tags.
fn fulfilled(t: &Value) -> bool {
    t["progress"].as_f64() == Some(1.0)
        && t["size"]
            .as_u64()
            .is_some_and(|n| n > 0 && t["total_size"] == n)
        && t["seeding_time"].as_u64().is_some_and(|s| s >= 11 * 86400)
        && t["ratio"].as_f64().is_some_and(|ratio| ratio > 1.0)
}
fn has(t: &Value, tag: &str) -> bool {
    t["tags"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .any(|s| s.trim() == tag)
}
fn attention(t: &Value, state: &str) -> bool {
    t["tracker"].as_str().is_none_or(str::is_empty)
        || !matches!(
            state,
            "uploading" | "stalledUP" | "forcedUP" | "downloading" | "stalledDL" | "forcedDL"
        )
}

fn reconcile_seed(c: &Value, t: &Value, h: &str) -> Result<()> {
    let met = fulfilled(t);
    if has(t, FULFILLED) != met {
        tags(c, h, met, FULFILLED)?;
    }
    if t["ratio_limit"].as_f64() != Some(-1.)
        || t["seeding_time_limit"].as_i64() != Some(-1)
        || t["inactive_seeding_time_limit"].as_i64() != Some(-1)
    {
        qb(
            c,
            "torrents/setShareLimits",
            &[
                ("hashes", h),
                ("ratioLimit", "-1"),
                ("seedingTimeLimit", "-1"),
                ("inactiveSeedingTimeLimit", "-1"),
            ],
        )?;
    }
    let state = string(t, "state")?;
    let attention = attention(t, state);
    if has(t, "seed-attention") != attention {
        tags(c, h, attention, "seed-attention")?;
    }
    if !met && matches!(state, "stoppedUP" | "pausedUP" | "queuedUP") && !has(t, "maintenance") {
        qb(c, "torrents/start", &[("hashes", h)])?;
    }
    Ok(())
}
fn login(c: &Value) -> Result<()> {
    qb(
        c,
        "auth/login",
        &[
            ("username", string(c, "username")?),
            ("password", string(c, "password")?),
        ],
    )?;
    Ok(())
}
type Batch = Vec<(&'static str, Value)>;
// Global seedbox settings are operator-owned. Report drift without
// interrupting the per-torrent seeding guard or exposing tracker URLs.
fn privacy_drift(prefs: &Value) -> Vec<&'static str> {
    [
        "dht",
        "pex",
        "lsd",
        "add_trackers_enabled",
        "add_trackers_from_url_enabled",
    ]
    .into_iter()
    .filter(|&key| {
        // Older Web APIs do not support URL-based tracker lists.
        if key == "add_trackers_from_url_enabled" && prefs.get(key).is_none() {
            return false;
        }
        prefs[key] != false
    })
    .collect()
}

fn report_privacy(prefs: &Value) {
    use std::sync::Mutex;
    static LAST: Mutex<Option<Vec<&'static str>>> = Mutex::new(None);
    let drift = privacy_drift(prefs);
    let mut last = LAST.lock().unwrap();
    if last.as_ref() == Some(&drift) {
        return;
    }
    if drift.is_empty() {
        eprintln!("qBittorrent PASS peer discovery and automatic tracker additions disabled");
    } else {
        eprintln!(
            "qBittorrent DRIFT disable or verify these preferences: {}",
            drift.join(", ")
        );
    }
    *last = Some(drift);
}

fn prepare(c: &Value, apply: bool) -> Result<()> {
    login(c)?;
    let prefs = qb(c, "app/preferences", &[])?;
    report_privacy(&prefs);
    let cats = qb(c, "torrents/categories", &[])?;
    let root = string(c, "save_root")?;

    check(
        string(&prefs, "save_path")?.trim_end_matches('/') == root
            && prefs["auto_tmm_enabled"] == true,
        "wrong default save path or automatic management disabled",
    )?;
    for key in [
        "max_ratio_enabled",
        "max_seeding_time_enabled",
        "max_inactive_seeding_time_enabled",
        "queueing_enabled",
    ] {
        check(
            prefs[key] == false,
            "unsafe global limits or queueing enabled",
        )?;
    }
    check(cats.is_object(), "missing categories")?;
    for k in ["movies", "tv"] {
        let name = string(c, k)?;
        if cats.get(name).is_none() {
            continue;
        }
        let dir = cats[name]["savePath"]
            .as_str()
            .ok_or("missing category path")?
            .trim_end_matches('/');
        check(
            dir.is_empty() || dir == name || dir == format!("{root}/{name}"),
            "conflicting category path",
        )?;
    }
    for k in ["movies", "tv"] {
        let cat = string(c, k)?;
        if apply && cats.get(cat).is_none() {
            qb(
                c,
                "torrents/createCategory",
                &[("category", cat), ("savePath", &format!("{root}/{cat}"))],
            )?;
            let updated = qb(c, "torrents/categories", &[])?;
            check(
                updated[cat]["savePath"] == format!("{root}/{cat}"),
                "category creation failed",
            )?;
        }
    }
    Ok(())
}
fn reconcile(c: &Value) -> Result<Batch> {
    prepare(c, true)?;
    let root = string(c, "save_root")?;
    let mut failed = false;
    let mut work = vec![];
    for k in ["movies", "tv"] {
        let cat = string(c, k)?;
        let items = qb(c, &format!("torrents/info?category={cat}"), &[])?;
        for item in items.as_array().ok_or("missing torrents")? {
            check(item["category"] == cat, "category mismatch")?;
            if string(item, "save_path")?.trim_end_matches('/') != format!("{root}/{cat}") {
                failed = true;
                eprintln!("unexpected save path in {cat}");
                continue;
            }
            let h = string_hash(&item["hash"])?;
            if let Err(e) = reconcile_seed(c, item, h) {
                failed = true;
                eprintln!("protection {h}: {e}");
                continue;
            }
            if item["progress"].as_f64() == Some(1.0) {
                work.push((k, item.clone()));
            }
        }
    }
    check(!failed, "incomplete protection")?;
    Ok(work)
}
fn transfer_batch(c: &Value, work: Batch) -> Result<()> {
    login(c)?;
    let mut failed = false;
    for (k, t) in work {
        let hash = string_hash(&t["hash"])?;
        if let Err(e) = transfer::sync(c, k, &t, hash) {
            failed = true;
            eprintln!("transfer {hash}: {e}");
            let _ = tags(c, hash, true, "sync-error");
        }
    }
    check(!failed, "incomplete reconciliation")
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn config() -> Result<Option<Value>> {
    if !Path::new("slot.json").try_exists()? {
        return Ok(None);
    }
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata("slot.json")?;
    check(
        m.is_file() && m.mode() & 0o077 == 0 && m.uid() == 1904,
        "slot.json must be private to media-library",
    )?;
    let v = serde_json::from_slice(&fs::read("slot.json")?)?;
    api::validate(&v)?;
    Ok(Some(v))
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    files: std::collections::BTreeMap<String, u64>,
    category: String,
    added: u64,
    imported: bool,
    #[serde(default)]
    retiring: bool,
    #[serde(default)]
    claimed: bool,
}
fn validate_receipt(data: &[u8]) -> Result<()> {
    let r: Receipt = serde_json::from_slice(data)?;
    check(
        !r.files.is_empty()
            && r.files
                .iter()
                .all(|(name, ino)| transfer::safe(name) && *ino > 0)
            && matches!(r.category.as_str(), "movies" | "tv")
            && r.added > 0
            && (!r.claimed || r.retiring)
            && (!r.imported || r.claimed),
        "invalid receipt",
    )
}
fn main() -> Result<()> {
    let mode = env::args()
        .nth(1)
        .ok_or("expected run, offline or health")?;
    if mode == "policy" {
        return links::policy::run(&env::args().skip(2).collect::<Vec<_>>());
    }
    if matches!(mode.as_str(), "receive" | "links") {
        return enroll::dispatch(&mode, &env::args().nth(2).ok_or("missing role")?);
    }
    env::set_current_dir("/persist/media-library")?;
    if mode == "health" {
        let stamp = fs::read_to_string("/run/media-library/ready")?.parse::<u64>()?;
        check(
            now()?.saturating_sub(stamp) < 180,
            "worker heartbeat expired",
        )?;
        return Ok(());
    }
    check(matches!(mode.as_str(), "run" | "offline"), "unknown mode")?;
    fs::create_dir_all("receipts")?;
    for entry in fs::read_dir("receipts")? {
        let p = entry?.path();
        if p.extension().is_none() {
            string_hash(&json!(p.file_name().and_then(|n| n.to_str())))?;
            validate_receipt(&fs::read(p)?)?;
        }
    }
    let c = config()?;
    // One transfer at a time. A long copy must never delay the seeding guard.
    let (send, recv) = std::sync::mpsc::sync_channel::<Batch>(0);
    let worker = c.clone();
    let thread = std::thread::Builder::new()
        .name("transfer".into())
        .spawn(move || {
            for batch in recv {
                if let Some(ref cfg) = worker {
                    if let Err(e) = transfer_batch(cfg, batch) {
                        eprintln!("media transfer: {e}");
                    }
                }
            }
        })?;
    loop {
        check(!thread.is_finished(), "transfer worker exited")?;
        let mut healthy = true;
        if mode == "run" {
            check(config()? == c, "configuration changed, reloading")?;
            if let Some(ref cfg) = c {
                match reconcile(cfg) {
                    Ok(batch) if !batch.is_empty() => {
                        let _ = send.try_send(batch);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        healthy = false;
                        eprintln!("seeding guard: {e}");
                    }
                }
            }
        }
        if healthy {
            fs::write("/run/media-library/next", now()?.to_string())?;
            fs::rename("/run/media-library/next", "/run/media-library/ready")?;
        }
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn privacy_audit_requires_explicit_disabled_flags() {
        let mut p = json!({"dht":false,"pex":false,"lsd":false,"add_trackers_enabled":false});
        assert!(privacy_drift(&p).is_empty());
        for k in [
            "dht",
            "pex",
            "lsd",
            "add_trackers_enabled",
            "add_trackers_from_url_enabled",
        ] {
            p[k] = json!(true);
            assert_eq!(privacy_drift(&p), [k]);
            p[k] = json!(false);
        }
        p.as_object_mut().unwrap().remove("lsd");
        assert_eq!(privacy_drift(&p), ["lsd"]);
    }
    #[test]
    fn reject_inconsistent_receipts() {
        let mut r = json!({"files":{"film.mkv":1},"category":"movies","added":1,"imported":false});
        assert!(validate_receipt(r.to_string().as_bytes()).is_ok());
        r["claimed"] = json!(true);
        assert!(validate_receipt(r.to_string().as_bytes()).is_err());
        r["retiring"] = json!(true);
        r["imported"] = json!(true);
        assert!(validate_receipt(r.to_string().as_bytes()).is_ok());
        r["files"] = json!({"../film.mkv":1});
        assert!(validate_receipt(r.to_string().as_bytes()).is_err());
    }
    #[test]
    fn unavailable_tracker_and_stops_need_attention() {
        let t = json!({"tracker":"ok"});
        assert!(!attention(&t, "stalledUP"));
        for state in [
            "missingFiles",
            "pausedUP",
            "queuedUP",
            "error",
            "stoppedUP",
            "unknown",
        ] {
            assert!(attention(&t, state));
        }
        assert!(attention(&json!({"tracker":""}), "stalledUP"));
    }
    #[test]
    fn requires_both_thresholds_independently_of_import() {
        let mut t =
            json!({"progress":1,"size":10,"total_size":10,"seeding_time":950400,"ratio":1.001});
        assert!(fulfilled(&t));
        for tags in [
            "",
            "sync-active",
            "sync-error",
            "sync-imported",
            "hnr-fulfilled, sync-imported",
        ] {
            t["tags"] = json!(tags);
            for (seconds, ratio, want) in [
                (950399, 5., false),
                (950400, 1., false),
                (950401, 0.99, false),
                (950400, 1.001, true),
            ] {
                t["seeding_time"] = json!(seconds);
                t["ratio"] = json!(ratio);
                assert_eq!(fulfilled(&t), want);
            }
        }
    }

    #[test]
    fn partial_or_unknown_data_revokes_eligibility() {
        let t = json!({"progress":1,"size":10,"total_size":10,"seeding_time":950400,"ratio":2,"tags":"hnr-fulfilled"});
        for (key, value) in [
            ("progress", json!(0.99)),
            ("size", json!(9)),
            ("ratio", json!(-1)),
            ("ratio", Value::Null),
            ("seeding_time", Value::Null),
            ("total_size", Value::Null),
        ] {
            let mut changed = t.clone();
            changed[key] = value;
            assert!(!fulfilled(&changed));
        }
    }
}
