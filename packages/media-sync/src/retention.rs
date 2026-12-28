//! Tracker clearance is an operator assertion made after the announce window.
//! A local clock, share ratio or a stale tag must never authorize deletion.
use super::*;

fn eligible(t: &Value) -> bool {
    t["progress"].as_f64() == Some(1.)
        && t["seeding_time"].as_u64().is_some_and(|n| n >= 11 * 86400)
        && t["size"]
            .as_u64()
            .is_some_and(|n| n > 0 && t["total_size"] == n)
        && has(t, "sync-imported")
        && has(t, PROTECTED)
        && ![
            "keep",
            "maintenance",
            "sync-error",
            "sync-active",
            "sync-complete",
        ]
        .iter()
        .any(|tag| has(t, tag))
}
fn confirmed(t: &Value, review: &Value, time: u64) -> bool {
    eligible(t)
        && t["state"] == "stoppedUP"
        && has(t, "seed-check")
        && has(t, "tracker-cleared")
        && has(t, "awaiting-clearance")
        && review["ready"] == true
        && review["hash"] == t["hash"]
        && review["added"] == t["added_on"]
        && review["category"] == t["category"]
        && review["content"] == t["content_path"]
        && review["stopped"]
            .as_u64()
            .and_then(|s| time.checked_sub(s))
            .is_some_and(|s| (3600..7200).contains(&s))
}

fn receipt(t: &Value, h: &str, k: &str) -> Result<Receipt> {
    let data = fs::read(Path::new("receipts").join(h))?;
    validate_receipt(&data)?;
    let r: Receipt = serde_json::from_slice(&data)?;
    check(
        r.imported && r.category == k && t["added_on"] == r.added,
        "missing matching import",
    )?;
    Ok(r)
}

fn delete(c: &Value, k: &str, h: &str, review: &Value) -> Result<()> {
    let files = transfer::manifest(&qb(c, &format!("torrents/files?hash={h}"), &[])?)?;
    let all = qb(c, "torrents/info", &[])?;
    let items = all.as_array().ok_or("missing torrents")?;
    let t = items
        .iter()
        .find(|t| t["hash"] == h)
        .ok_or("torrent disappeared")?;
    let r = receipt(t, h, k)?;
    let root = format!("{}/{}", string(c, "save_root")?, string(c, k)?);
    let top = files[0].0.split('/').next().unwrap();
    let content = format!("{root}/{top}");
    check(
        confirmed(t, review, now()?)
            && t["category"] == c[k]
            && string(t, "save_path")?.trim_end_matches('/') == root
            && t["content_path"] == content
            && files.len() == r.files.len()
            && files.iter().all(|(name, _)| r.files.contains_key(name)),
        "remote release changed",
    )?;
    for other in items.iter().filter(|o| o["hash"] != h) {
        let path = Path::new(string(other, "content_path")?);
        check(
            !path.starts_with(&content) && !Path::new(&content).starts_with(path),
            "shared remote path",
        )?;
    }
    qb(
        c,
        "torrents/delete",
        &[("hashes", h), ("deleteFiles", "true")],
    )?;
    Ok(())
}

// Returns true while the seeding guard should leave this specific stop alone.
pub fn check_review(c: &Value, k: &str, h: &str, t: &Value) -> Result<bool> {
    let path = Path::new("reviews").join(h);
    let time = now()?;
    if path.try_exists()? {
        let mut r: Value = serde_json::from_slice(&fs::read(&path)?)?;
        if eligible(t)
            && has(t, "seed-check")
            && t["state"] == "stoppedUP"
            && r["added"] == t["added_on"]
            && r["category"] == t["category"]
            && r["content"] == t["content_path"]
        {
            let stopped = r["stopped"].as_u64().unwrap_or(time);
            if !r["stopped"].is_u64() {
                r["stopped"] = json!(time);
                save(&path, &r)?;
            }
            let age = time.checked_sub(stopped).unwrap_or(u64::MAX);
            if age < 7200 {
                if confirmed(t, &r, time) {
                    delete(c, k, h, &r)?;
                    fs::remove_file(path)?;
                } else if has(t, "tracker-cleared") {
                    tags(c, h, false, "tracker-cleared")?;
                } else if age >= 3600 && !has(t, "awaiting-clearance") {
                    tags(c, h, true, "awaiting-clearance")?;
                    r["ready"] = json!(true);
                    save(&path, &r)?;
                }
                return Ok(true);
            }
        }
        tags(c, h, false, "seed-check,tracker-cleared,awaiting-clearance")?;
        fs::remove_file(path)?;
        return Ok(false);
    }
    if has(t, "tracker-cleared") || has(t, "awaiting-clearance") {
        tags(c, h, false, "tracker-cleared,awaiting-clearance")?;
    } else if has(t, "seed-check")
        && eligible(t)
        && matches!(
            t["state"].as_str(),
            Some("stalledUP" | "uploading" | "forcedUP")
        )
        && !attention(t, string(t, "state")?)
    {
        receipt(t, h, k)?;
        save(
            &path,
            &json!({"hash":h,"added":t["added_on"],"category":t["category"],"content":t["content_path"]}),
        )?;
        qb(c, "torrents/stop", &[("hashes", h)])?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clearance_requires_fresh_stopped_identity_and_full_import() {
        let tags = "hnr-protected, sync-imported, seed-check, awaiting-clearance, tracker-cleared";
        let t = json!({"hash":"abc","category":"movies","content_path":"/a","added_on":10,"tags":tags,"state":"stoppedUP","size":8,"total_size":8,"progress":1,"seeding_time":950400});
        let r = json!({"hash":"abc","added":10,"category":"movies","content":"/a","ready":true,"stopped":100});
        assert!(confirmed(&t, &r, 3700));
        for time in [0, 3699, 7300] {
            assert!(!confirmed(&t, &r, time));
        }
        for (key, value) in [
            ("state", json!("stalledUP")),
            ("added_on", json!(11)),
            ("size", json!(7)),
            ("seeding_time", json!(864000)),
            ("category", json!("tv")),
            ("content_path", json!("/b")),
            ("hash", json!("abc2")),
            ("tags", json!(format!("{tags}, keep"))),
            ("tags", json!(tags.replace("tracker-cleared", ""))),
        ] {
            let mut changed = t.clone();
            changed[key] = value;
            assert!(!confirmed(&changed, &r, 3700));
        }
    }
}
