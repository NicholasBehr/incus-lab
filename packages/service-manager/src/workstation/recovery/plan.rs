//! Lost-host inventory. Only the workstation, vault and off-site repositories
//! participate. Reading evidence never imports it or advances the trust head.
use super::*;

struct Candidate {
    date: String,
    archive_id: String,
    revision: String,
    image: String,
    dependencies: String,
    catalog: Catalog,
    transaction: i64,
}

fn dependencies(manifest: &Value) -> Result<String> {
    let meta = &manifest["recovery_metadata"];
    let external = meta["external_dependencies"]
        .as_object()
        .ok_or("Missing external dependencies")?;
    let mut devices = BTreeMap::new();
    for (device, spec) in external {
        // Avoid disclosing host-side paths or other device configuration.
        devices.insert(device, spec["path"].as_str().unwrap_or("unmounted"));
    }
    Ok(serde_json::to_string(&devices)?)
}

fn latest(repo: Repository<'_>, transaction: i64) -> Result<Candidate> {
    let point = repo
        .points(None)?
        .into_iter()
        .max_by_key(|p| p.ns)
        .ok_or("No complete recovery point")?;
    let (revision, image, manifest) = repo.inspect_manifest(point.archive)?;
    repo.check_inventory()?;
    Ok(Candidate {
        date: point.date,
        archive_id: point.ident.to_owned(),
        revision,
        image,
        dependencies: dependencies(&manifest)?,
        catalog: repo.catalog,
        transaction,
    })
}

fn missing<'a>(placements: &'a Value, host: &str, active: &BTreeSet<&str>) -> Result<Vec<&'a str>> {
    Ok(placements
        .as_object()
        .ok_or("Missing placement map")?
        .iter()
        .filter(|(name, site)| **site == host && !active.contains(name.as_str()))
        .map(|(name, _)| name.as_str())
        .collect())
}

pub fn recovery_plan(cfg: &Value, fleet: &Value) -> Result<()> {
    let trust = &cfg["trust"];
    let host = s(&trust["host"])?;
    let placements = &fleet["placements"];
    println!("Recovery inventory for {host}   •   metadata only, no host connection");
    println!("Borg cannot recover disabled backups or external devices. Check independent dependencies first.");
    let dir = tempfile::tempdir()?;
    let work = dir.path();
    select_keys(cfg, work)?;
    let mut records = vault::scoped_records(cfg, None)?;
    records.sort_by_key(|(_, req, _)| (req["name"].to_string(), req["id"].to_string()));
    let transport = transport(trust, work)?;
    let storage = s(&trust["storage"])?;
    let remote = |cmd: &str| storage_command(&transport, storage, cmd);
    let candidates = parallel(&records, |record| {
        let path = format!("borg/{}", basename(&record.1)?);
        let before = transaction(&remote, &path)?;
        let point = latest(Repository::open(record, work, &transport, &remote)?, before)?;
        require(
            before >= 0 && transaction(&remote, &path)? == before,
            "Missing or changing transaction log",
        )?;
        Ok(point)
    })?;
    let mut active = BTreeSet::new();
    let mut retired = vec![];
    let mut blocked = false;
    for ((item, req, data), result) in records.iter().zip(candidates) {
        let service = s(&req["name"])?;
        let sid = s(&req["id"])?;
        let repo = s(&data["repository"])?;
        let point = match result {
            Err(e) => {
                println!("BLOCKED  {service}  {sid}   {e}");
                blocked = true;
                continue;
            }
            Ok(point) => point,
        };
        let evidence = match maintenance::recovery_evidence(
            cfg,
            sid,
            item,
            repo,
            point.transaction,
            &point.catalog,
        ) {
            Ok((head, true)) => {
                retired.push((service, sid, head));
                continue;
            }
            Ok((head, false)) => head,
            Err(e) => {
                blocked = true;
                format!("UNCONFIRMED ({e})")
            }
        };
        let location = placements[service].as_str().unwrap_or("unassigned");
        if location != host || !active.insert(service) {
            println!(
                "BLOCKED  ambiguous or missing placement for {service}. Inspect every service ID."
            );
            blocked = true;
        }
        println!(
            "{service}  {sid}   placement {location}   {} UTC",
            point.date
        );
        println!(
            "  Kind       {}   Source {}",
            s(&data["kind"])?,
            s(&data["source"])?
        );
        println!(
            "  Revision   {}\n  Root       {}\n  Archive    {}\n  Repository {repo}",
            point.revision, point.image, point.archive_id
        );
        println!("  Evidence   {evidence}");
        if point.dependencies != "{}" {
            println!(
                "  External   {}   provide separately before restore",
                point.dependencies
            );
        }
    }
    if !retired.is_empty() {
        println!("Retired or revoked in signed evidence • excluded from active placements");
        for (service, sid, head) in retired {
            println!("  {service}  {sid}   {head}");
        }
    }
    for service in missing(placements, host, &active)? {
        println!("BLOCKED  {service}  no usable active point. Check disabled backups, retirement and missing escrow.");
        blocked = true;
    }
    println!("Compare audit digests with independent records. Fence the lost machine and revoke writers before replacement.");
    require(
        !blocked,
        "Recovery inventory incomplete. Reconcile the flagged services before restoring.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_placement_excludes_other_sites() -> Result<()> {
        let placements = json!({"app":"east","off":"east","remote":"west"});
        assert_eq!(
            missing(&placements, "east", &BTreeSet::from(["app"]))?,
            ["off"]
        );
        assert!(missing(&Value::Null, "east", &BTreeSet::new()).is_err());
        Ok(())
    }
    #[test]
    fn external_dependencies_exclude_host_secrets_and_escape_control_characters() -> Result<()> {
        let m = json!({"recovery_metadata":{"external_dependencies":{"disk":{"path":"/data\n","source":"secret"}}}});
        assert_eq!(dependencies(&m)?, r#"{"disk":"/data\n"}"#);
        assert!(dependencies(&json!({})).is_err());
        Ok(())
    }
}
