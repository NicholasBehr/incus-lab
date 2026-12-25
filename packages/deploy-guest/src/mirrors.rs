//! Public release metadata is discovery information only. Every download still
//! requires a successful CI push, exact Git contract and attested SHA256SUMS.
use super::*;
use backup_guests::lifecycle::upgrade::version;
use std::os::unix::fs::OpenOptionsExt;

const CHUNK: u64 = 1 << 30;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    revision: String,
    run_id: u64,
    artifact_id: u64,
    digest: String,
    checksums: String,
    size: u64,
}

fn parse(entry: &Value) -> Result<Option<Release>> {
    let Some(tag) = entry["tag_name"]
        .as_str()
        .and_then(|t| t.strip_prefix("guest-"))
    else {
        return Ok(None);
    };
    if entry["draft"] != false || entry["prerelease"] != false {
        return Ok(None);
    }
    let (kind, number) = tag.rsplit_once('-').ok_or("invalid guest release tag")?;
    require(name(kind), "invalid guest release name")?;
    version(number)?;
    let m: Manifest =
        serde_json::from_str(entry["body"].as_str().ok_or("missing release manifest")?)?;
    require(
        m.run_id > 0
            && m.artifact_id > 0
            && m.size > 0
            && hex(&m.revision, &[40, 64])
            && entry["target_commitish"] == m.revision
            && hex(&m.digest, &[64])
            && hex(&m.checksums, &[64]),
        "invalid guest release manifest",
    )?;
    let mut parts = entry["assets"]
        .as_array()
        .ok_or("missing release assets")?
        .iter()
        .collect::<Vec<_>>();
    require(
        parts.len() as u64 == m.size.div_ceil(CHUNK),
        "incorrect release part count",
    )?;
    parts.sort_by_key(|p| p["name"].as_str());
    let mut assets = Vec::new();
    let mut remaining = m.size;
    for (i, part) in parts.iter().enumerate() {
        let size = CHUNK.min(remaining);
        require(
            part["name"] == format!("guest.zip.{i:04}")
                && part["state"] == "uploaded"
                && part["size"] == size,
            "incorrect release part",
        )?;
        assets.push((
            part["id"]
                .as_u64()
                .filter(|id| *id > 0)
                .ok_or("invalid release asset ID")?,
            size,
        ));
        remaining -= size;
    }
    Ok(Some(Release {
        kind: kind.into(),
        version: number.into(),
        revision: m.revision,
        id: m.artifact_id,
        run_id: m.run_id,
        digest: m.digest,
        size: Some(m.size),
        assets,
        checksums: Some(m.checksums),
    }))
}

// The catalog reports the most recently published host manifest. Activation
// independently resolves the main tip and verifies its run and attestation.
fn host_manifest(entry: &Value) -> Option<(&str, &str)> {
    let sha = entry["tag_name"].as_str()?.strip_prefix("host-")?;
    if !hex(sha, &[40, 64])
        || entry["target_commitish"] != sha
        || entry["draft"] != false
        || entry["prerelease"] != false
        || !entry["assets"]
            .as_array()?
            .iter()
            .any(|a| a["name"] == "host.json" && a["state"] == "uploaded")
    {
        return None;
    }
    Some((entry["published_at"].as_str()?, sha))
}

pub(super) fn list(config: &Config) -> Result<(Vec<Release>, Option<String>)> {
    let mut latest = None;
    let mut result = Vec::new();
    for page in 1.. {
        let data = download::metadata(config, &format!("releases?per_page=100&page={page}"))?;
        let entries = data.as_array().ok_or("invalid GitHub releases response")?;
        for entry in entries {
            if let Some((time, sha)) = host_manifest(entry) {
                latest = latest.max(Some((time.to_owned(), sha.to_owned())));
            }
            if let Some(release) = parse(entry)? {
                result.push(release);
            }
        }
        if entries.len() < 100 {
            break;
        }
    }
    Ok((result, latest.map(|(_, sha)| sha)))
}

pub(super) fn catalog(releases: &[Release], host: Option<String>) -> Result<()> {
    let mut guests: BTreeMap<&str, Value> = BTreeMap::new();
    for r in releases {
        if let Some(previous) = guests.get(r.kind.as_str()) {
            let prior = version(
                previous["version"]
                    .as_str()
                    .ok_or("invalid prior version")?,
            )?;
            if prior >= version(&r.version)? {
                continue;
            }
        }
        guests.insert(
            &r.kind,
            json!({"version":r.version,"revision":r.revision,"run_id":r.run_id}),
        );
    }
    let now = stamp()?;
    let directory = Path::new(releases::JOURNALS).parent().unwrap();
    let pending = directory.join(format!(".releases-{now}"));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&pending)?;
    serde_json::to_writer(
        &mut file,
        &json!({"observed_at":now / 1_000_000_000,"guests":guests,"host_revision":host}),
    )?;
    file.sync_all()?;
    fs::rename(pending, directory.join("releases.json"))?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_published_host_manifests_are_advertised() {
        let sha = "a".repeat(64);
        let mut entry = json!({"tag_name":format!("host-{sha}"),"target_commitish":sha,
            "draft":false,"prerelease":false,"published_at":"today",
            "assets":[{"name":"host.json","state":"uploaded"}]});
        assert_eq!(host_manifest(&entry), Some(("today", sha.as_str())));
        entry["draft"] = json!(true);
        assert!(host_manifest(&entry).is_none());
    }
    #[test]
    fn fail_closed_on_partial_or_rebound_mirror() {
        let sha = "a".repeat(64);
        let mut entry = json!({"tag_name":"guest-home-assistant-1.2.3","draft":false,"prerelease":false,
            "target_commitish":sha, "body":json!({"revision":sha,"run_id":2,"artifact_id":3,
                "digest":sha,"checksums":sha,"size":CHUNK+17}).to_string(),
            "assets":[{"name":"guest.zip.0001","id":7,"size":17,"state":"uploaded"},
                      {"name":"guest.zip.0000","id":6,"size":CHUNK,"state":"uploaded"}]});
        assert_eq!(
            parse(&entry).unwrap().unwrap().assets,
            [(6, CHUNK), (7, 17)]
        );
        entry["target_commitish"] = json!("main");
        assert!(parse(&entry).is_err());
        entry["target_commitish"] = json!(sha);
        entry["assets"][0]["name"] = json!("guest.zip.0000");
        assert!(parse(&entry).is_err());
        entry["assets"].as_array_mut().unwrap().pop();
        assert!(parse(&entry).is_err());
        entry["draft"] = json!(true);
        assert!(parse(&entry).unwrap().is_none());
    }
}
