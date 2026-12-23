//! Read-only migration feasibility. No reservation, writer or guest changes.
//! Only a future, independently fenced transfer can authorize a change of owner.
use super::*;

const USAGE: &str =
    "Use deploy migrate NAME --from SOURCE --to DESTINATION --plan. Cutover is unavailable.";

fn hosts<'a>(fleet: &'a Value, service: &str, from: &str, to: &str) -> Result<(&'a str, &'a str)> {
    name(service)?;
    let a = canonical(fleet, from)?;
    let b = canonical(fleet, to)?;
    require(
        a["machineId"] != b["machineId"] && a["host"] != b["host"],
        "Source and destination must be different machines.",
    )?;
    require(
        fleet["placements"][service] == a["host"],
        "Source differs from the recorded placement. Check deploy hosts --json.",
    )?;
    Ok((s(&a["host"])?, s(&b["host"])?))
}

// Reuse the fleet protocol and its serialized sudo fallback. The host checks
// the logical name and machine ID again in the privileged gateway.
fn fetch(cfg: &Value, args: &[&str], reason: &str) -> Result<Value> {
    require(crate::cli::read_only(args), USAGE)?;
    let mut row = query(cfg, args, false)?;
    if row.is_null() {
        eprintln!("Authenticate on {}", s(&cfg["trust"]["host"])?);
        row = query(cfg, args, true)?;
    }
    require(row["ok"] == true, reason)?;
    Ok(row["data"].take())
}

fn check_source(row: &Value, doctor: &Value) -> Result<()> {
    let [state] = list(&doctor["services"])? else {
        return Err("Expected one source recovery record.".into());
    };
    let protected = row["phase"] == "protected"
        && row["instance"] == "Running"
        && row["signed"] == true
        && row["root"] == row["image"];
    let verified = doctor["schema"] == 1
        && doctor["healthy"] == true
        && state["catalog"] == "matched"
        && state["verification"] == "recent"
        && state["signed"] == true
        && state["protection"] == "current";
    require(
        protected && verified,
        "Check backup doctor. A current signed source recovery pair is required.",
    )?;
    for key in [
        "name",
        "service_id",
        "repository",
        "revision",
        "image",
        "archive",
        "instance",
        "windows",
    ] {
        require(
            !row[key].is_null() && row[key] == state[key],
            "Source changed during inspection. Rerun the migration preview.",
        )?;
    }
    valid(
        "[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}",
        s(&row["instance_uuid"])?,
    )?;
    hexid(s(&row["service_id"])?, 32)?;
    hexid(s(&row["root"])?, 64)?;
    name(s(&row["kind"])?)?;
    crate::cli::version(s(&row["current"])?)?;
    Ok(())
}

fn check_release(source: &Value, images: &Value) -> Result<()> {
    let found = list(images)?.iter().any(|img| {
        img["image"] == source["root"]
            && img["kind"] == source["kind"]
            && img["revision"] == source["revision"]
            && img["version"] == source["current"]
    });
    require(
        found,
        "Import the exact release on the destination and inspect deploy images.",
    )
}

fn check_lineage(doctor: &Value, pair: &Value) -> Result<()> {
    let rel = &doctor["services"][0];
    for (remote, independent) in [
        ("repository_id", "repository_id"),
        ("archive_id", "archive_id"),
        ("image_archive_id", "image_id"),
    ] {
        require(
            rel[remote] == pair[independent] && rel[remote].is_string(),
            "Host and independent recovery IDs differ. Inspect backup doctor and inventory.",
        )?;
        hexid(s(&rel[remote])?, 64)?;
    }
    Ok(())
}

fn check_target(source: &Value, pair: &Value, landing: &Value) -> Result<()> {
    require(
        landing["schema"] == 1
            && landing["phase"] == "plan"
            && landing["name"] == source["name"]
            && landing["image"] == source["root"]
            && landing["revision"] == source["revision"]
            && landing["kind"] == source["kind"]
            && landing["type"] == pair["type"]
            && matches!(
                landing["policy"]["mode"].as_str(),
                Some("scheduled" | "manual")
            )
            && landing["policy"]["windows"] == source["windows"],
        "Destination release or policy differs from the protected source.",
    )?;
    require(
        pair["external"].as_object().is_some_and(|d| d.is_empty()),
        "External disk dependencies are outside Borg. Reconcile them before planning a move.",
    )?;
    let volumes = landing["volumes"]
        .as_object()
        .ok_or("Missing target volumes")?;
    let archived = list(&pair["volumes"])?;
    require(
        volumes.contains_key("persist") && volumes.len() == archived.len(),
        "Different number of persistence volumes.",
    )?;
    for (role, vol) in volumes {
        require(
            matches!(role.as_str(), "persist" | "persist-data")
                && archived.iter().any(|old| {
                    old["mount"] == format!("/{role}")
                        && old["pool"] == vol["pool"]
                        && old["source"]
                            == format!("{}-{role}", source["name"].as_str().unwrap_or_default())
                }),
            "Destination persistence layout differs. Review pools and volumes.",
        )?;
    }
    Ok(())
}

pub(super) fn plan(file: &Path, args: &[&str]) -> Result<()> {
    let [service, "--from", from, "--to", to, "--plan"] = args else {
        return Err(USAGE.into());
    };
    let (fleet, mut profiles) = api::fleet_profiles(file)?;
    let (from, to) = hosts(&fleet, service, from, to)?;
    for row in list(&fleet["hosts"])? {
        profiles.get_mut(s(&row["host"])?).ok_or("Missing host")?["machineId"] =
            row["machineId"].clone();
    }
    let a = &profiles[from];
    let b = &profiles[to];
    for key in ["storage", "pin22", "pin23"] {
        require(
            a["trust"][key] == b["trust"][key],
            "Storage account or host key differs between profiles.",
        )?;
    }
    println!("Offline migration preview   {service}   {from} → {to}");
    api::terminal()?;
    let head = api::reviewed_snapshot(file, &fleet, &profiles)?;
    let rows = collect(&profiles, &["fleet", "status", "--json"]);
    locate(&fleet, service, &rows)?;
    let source = list(&rows[from]["data"])?
        .iter()
        .find(|r| r["name"] == *service)
        .ok_or("Source missing")?;
    for (host, result) in &rows {
        if host != from {
            require(
                list(&result["data"])?
                    .iter()
                    .all(|r| r["service_id"] != source["service_id"] || r["service_id"].is_null()),
                "Service ID already exists on another host. Reconcile ownership first.",
            )?;
        }
    }
    let doctor = fetch(
        a,
        &["doctor", service, "--json"],
        "Source backup doctor failed. Verify the source recovery pair.",
    )?;
    check_source(source, &doctor)?;
    let image = s(&source["root"])?;
    let kind = s(&source["kind"])?;
    let images = fetch(
        b,
        &["fleet", "images", kind, "--json"],
        "Cannot read destination image catalog.",
    )?;
    check_release(source, &images)?;
    let reason = format!(
        "Destination admission failed. Check quotas, profiles and devices with deploy -H {to} create {service} {image} --plan."
    );
    let landing = fetch(
        b,
        &["deploy", "create", service, image, "--plan", "--json"],
        &reason,
    )?;
    let pair = api::migration_snapshot(a, source)?;
    check_lineage(&doctor, &pair)?;
    check_target(source, &pair, &landing)?;
    let bytes = pair["bytes"].as_u64().ok_or("Missing archive size")?;
    let mib = bytes as f64 / 1048576.0;
    println!("Signed fleet     {head}");
    println!("Backup evidence  {}", s(&pair["evidence"])?);
    println!(
        "Service ID       {}   Incus UUID {}",
        s(&source["service_id"])?,
        s(&source["instance_uuid"])?
    );
    println!(
        "Release          {kind} {}   {}",
        s(&source["current"])?,
        s(&source["revision"])?
    );
    println!("Root image       {image}");
    println!(
        "Repository       {}   {}",
        s(&source["repository"])?,
        s(&pair["repository_id"])?
    );
    println!(
        "Rollback point   {} UTC   {}",
        api::point_time(s(&source["archive"])?)?,
        s(&pair["archive_id"])?
    );
    println!("Image archive    {}", s(&pair["image_id"])?);
    println!(
        "Destination      {} CPU   {} RAM   {} root",
        s(&landing["cpu"])?,
        s(&landing["memory"])?,
        s(&landing["root_size"])?
    );
    println!("Volumes          {}", landing["volumes"]);
    println!(
        "Data restore     {mib:.1} MiB logical   {:.0}–{:.0}s at 100 and 25 MiB/s respectively",
        (mib / 100.).ceil(),
        (mib / 25.).ceil()
    );
    println!("Downtime also includes shutdown, final backup, fencing, writer handoff and application startup.");
    println!("Metadata checked. No data readback, reservation or writer changes. Cutover is unavailable.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> Value {
        json!({
            "phase":"protected","name":"svc","kind":"kafka","revision":"f".repeat(40),
            "signed":true,"service_id":"a".repeat(32),"instance":"Running",
            "instance_uuid":"12345678-1234-1234-1234-123456789abc",
            "repository":"borg/svc-aaaaaaaaaaaa","archive":"lab--prod--svc--backup-guests-1-2",
            "current":"1.0.0","root":"c".repeat(64),"image":"c".repeat(64),"windows":["night"]
        })
    }
    #[test]
    fn selectors_do_not_move_ownership() {
        let fleet = json!({"hosts":[{"host":"one","aliases":["lab"],"machineId":"1".repeat(32)},
            {"host":"two","aliases":[],"machineId":"2".repeat(32)}],"placements":{"svc":"one"}});
        assert_eq!(hosts(&fleet, "svc", "lab", "two").unwrap(), ("one", "two"));
        assert!(hosts(&fleet, "svc", "lab", "one").is_err());
        assert!(hosts(&fleet, "svc", "two", "one").is_err());
        assert!(hosts(&fleet, "other", "one", "two").is_err());
        assert!(plan(
            Path::new("missing"),
            &["svc", "--from", "one", "--to", "two"]
        )
        .unwrap_err()
        .to_string()
        .contains("unavailable"));
    }

    #[test]
    fn destination_query_only_admits_a_plan_for_a_pinned_image() {
        let fp = "a".repeat(64);
        let args = ["deploy", "create", "svc", fp.as_str(), "--plan", "--json"];
        assert!(crate::cli::read_only(&args));
        assert_eq!(validate(&args).unwrap(), crate::cli::Operation::Forward);
        assert!(!crate::cli::read_only(&args[..4]));
        assert!(validate(&["deploy", "create", "svc", "svc-latest", "--plan", "--json"]).is_err());
        assert!(!crate::cli::read_only(&[
            "deploy", "create", "svc", &fp, "--json"
        ]));
    }

    #[test]
    fn stale_source_or_divergent_catalog_blocks_the_move() -> Result<()> {
        let src = source();
        let mut row = src.clone();
        row["catalog"] = json!("matched");
        row["verification"] = json!("recent");
        row["protection"] = json!("current");
        row["repository_id"] = json!("d".repeat(64));
        row["archive_id"] = json!("e".repeat(64));
        row["image_archive_id"] = json!("f".repeat(64));
        let doctor = json!({"schema":1,"healthy":true,"services":[row]});
        let pair = json!({"repository_id":row["repository_id"],"archive_id":row["archive_id"],"image_id":row["image_archive_id"]});
        check_source(&src, &doctor)?;
        check_lineage(&doctor, &pair)?;
        for key in [
            "catalog",
            "protection",
            "signed",
            "verification",
            "archive",
            "revision",
            "service_id",
        ] {
            let mut changed = doctor.clone();
            changed["services"][0][key] = Value::Null;
            assert!(check_source(&src, &changed).is_err(), "{key}");
        }
        for key in ["repository_id", "archive_id", "image_id"] {
            let mut changed = pair.clone();
            changed[key] = json!("0".repeat(64));
            assert!(check_lineage(&doctor, &changed).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn release_dependencies_and_volume_ownership_must_match() -> Result<()> {
        let src = source();
        let release = json!({"image":src["image"],"kind":"kafka","version":"1.0.0","revision":src["revision"]});
        check_release(&src, &json!([release]))?;
        let mut wrong = release.clone();
        wrong["revision"] = json!("a".repeat(40));
        assert!(check_release(&src, &json!([wrong])).is_err());
        let landing = json!({"schema":1,"phase":"plan","name":"svc","kind":"kafka","image":src["root"],
            "revision":src["revision"],"type":"container","policy":{"mode":"scheduled","windows":["night"]},
            "volumes":{"persist":{"pool":"fast","size":"32GiB"}}});
        let pair = json!({"type":"container","external":{},"volumes":[{"source":"svc-persist","pool":"fast","mount":"/persist"}]});
        check_target(&src, &pair, &landing)?;
        for (key, v) in [
            ("external", json!({"share":{}})),
            ("type", json!("virtual-machine")),
            ("volumes", json!([])),
        ] {
            let mut changed = pair.clone();
            changed[key] = v;
            assert!(check_target(&src, &changed, &landing).is_err(), "{key}");
        }
        let mut changed = pair;
        changed["volumes"][0]["source"] = json!("other-persist");
        assert!(check_target(&src, &changed, &landing).is_err());
        Ok(())
    }
}
