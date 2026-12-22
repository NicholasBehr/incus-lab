//! Sign each enrollment phase only after independently observing the provider.
use super::*;
use zeroize::Zeroizing;

// Verify a fresh synthetic archive from an isolated copy with no provider key
// or configuration. For adoption, import into an empty local repository and
// compare encrypted key material without downloading the existing data set.
fn verify_recovery(
    work: &Path,
    transport: &[String],
    req: &Value,
    saved: &Value,
    proof: &Value,
    remote: &impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<()> {
    let repository = s(&saved["repository"])?;
    let copy = work.join("key-test");
    let path = copy.to_str().ok_or("invalid temporary path")?;
    let scratch = work.join("scratch");
    let password = s(&saved["password"])?;
    let local = Borg {
        base: &scratch,
        transport: &[],
        password,
    };
    let adopting = !req["existing"].is_null();
    if adopting {
        local.call(&["init", "--encryption=repokey-blake2", path], b"")?;
    } else {
        let directory = format!("borg/{}/data", basename(req)?);
        require(
            text(remote(&format!("ls {directory}"))?)?
                .split_whitespace()
                .eq(["0"]),
            "unexpected probe segment layout",
        )?;
        let names = text(remote(&format!("ls {directory}/0"))?)?;
        let segments = names.split_whitespace().collect::<Vec<_>>();
        require(
            (1..=16).contains(&segments.len()),
            "unexpected probe segment count",
        )?;
        let files = copy.join("data/0");
        private_dir(&files)?;
        for segment in segments {
            valid("[0-9]{1,6}", segment)?;
            let mut file = fs::File::create_new(files.join(segment))?;
            file.write_all(&remote(&format!("cat {directory}/0/{segment}"))?)?;
        }
    }
    let config = copy.join("config");
    fs::write(&config,format!("[repository]\nversion = 1\nsegments_per_dir = 1000\nmax_segment_size = 524288000\nid = {repository}\n"))?;
    local.call(&["key", "import", path, "-"], s(&saved["key"])?.as_bytes())?;
    if !adopting {
        require(
            local.call(
                &[
                    "extract",
                    "--stdout",
                    &format!("{path}::{}", probe(req)?),
                    "probe",
                ],
                b"",
            )? == payload(req)?,
            "recovery using only the escrowed key failed",
        )?;
    }
    let config = storage::repository_config(&fs::read_to_string(config)?)?;
    let encrypted = config
        .get("key")
        .ok_or("missing imported key")?
        .split_whitespace()
        .collect::<String>();
    let reader = work.join("reader");
    let client = Borg {
        base: &reader,
        transport,
        password,
    };
    let target = url(req)?;
    let (_, catalog) = client.inventory(&target, Some(repository))?;
    let archive = s(&proof["archive"])?;
    require(
        catalog.get(archive).map(String::as_str) == Some(s(&proof["archive_id"])?),
        "archive ID mismatch",
    )?;
    let export = text(client.call(&["key", "export", &target, "-"], b"")?)?;
    let mut lines = export.lines();
    require(
        lines.next() == Some(&format!("BORG_KEY {repository}"))
            && !encrypted.is_empty()
            && encrypted == lines.collect::<String>(),
        "recovered key differs from repository",
    )?;
    let source = format!("{target}::{archive}");
    if adopting {
        let manifest =
            decode(client.call(&["extract", "--stdout", &source, "manifest.json"], b"")?)?;
        let binding = json!({"service_id":req["id"],"repository_id":repository,"revision":req["revision"],"image":req["image"]});
        require(
            manifest["binding"] == binding
                && manifest["instance"] == req["name"]
                && manifest["project"] == "prod"
                && manifest["host"] == req["trust"]["host"],
            "adopted recovery point does not belong to the approved deployment",
        )?;
    } else {
        require(
            catalog.len() == 1
                && client.call(&["extract", "--stdout", &source, "probe"], b"")? == payload(req)?,
            "unexpected inventory or incorrect recovered probe",
        )?;
    }
    Ok(())
}

fn bind_intent(state: &Path, req: &Value, observed: Option<&str>) -> Result<()> {
    let path = state.join("intent.json");
    let mut binding = json!({});
    for key in ["id", "name", "operation", "writer", "trust", "existing"] {
        binding[key] = req[key].clone();
    }
    if path.try_exists()? {
        require(
            decode(fs::read(path)?)? == binding,
            "local enrollment identity changed",
        )
    } else {
        require(
            !req["existing"].is_null() || observed.is_none(),
            "unexpected pre-existing repository",
        )?;
        save(&path, &binding)
    }
}
fn transaction_baseline(
    state: &Path,
    req: &Value,
    repository: &str,
    pending: bool,
    current: i64,
) -> Result<i64> {
    let path = state.join("baseline.json");
    if pending {
        let prior = decode(fs::read(path)?)?;
        require(
            prior["repository"] == repository && prior["operation"] == req["operation"],
            "missing transaction evidence for interrupted probe",
        )?;
        let before = num(&prior["before"])?;
        require(
            before >= -1 && before <= current,
            "transaction log moved backwards",
        )?;
        Ok(before)
    } else {
        save(
            &path,
            &json!({"repository":repository,"operation":req["operation"],"before":current}),
        )?;
        Ok(current)
    }
}

pub fn session(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    cfg: &Value,
    service: &str,
    work: &Path,
    console: Option<&mut console::Console>,
) -> Result<Option<String>> {
    let trust = &cfg["trust"];
    let req = receive(reader)?;
    validate_request(&req, trust, service)?;
    fresh(&req)?;
    let managed = console.is_some();
    if let Some(ui) = console {
        ui.challenge(&req)?;
    }
    let repo = basename(&req)?;
    let path = format!("borg/{repo}");
    let storage = s(&trust["storage"])?;
    let signing = work.join("signingKey.pub");
    require(
        req["writer"] != cfg["storageKey"],
        "administrative key cannot be a writer",
    )?;
    let (state, _guard) = locked_state(&req)?;
    let transport = transport(trust, work)?;
    let remote = |cmd: &str| storage_command(&transport, storage, cmd);
    let service_id = s(&req["id"])?;
    let vault = s(&trust["vault"])?;
    println!("Host          {}\nService       {service}\nService ID    {service_id}\nStorage       {storage}\nRepository    /home/{path}\nVault         {vault}",s(&trust["host"])?);
    if !managed {
        writer_instructions(&remote, &req)?;
    }
    let adopting = !req["existing"].is_null();
    if adopting {
        println!("Adopting existing history with a fresh, full service backup.");
    }
    if managed && !adopting {
        println!("Also sign and escrow the first verified recovery pair after backup. No removals will be authorized.");
    }
    approve(&format!(
        "Enroll {service} from {} and escrow its recovery material in 1Password?",
        s(&cfg["hostAddress"])?
    ))?;
    if managed {
        require(
            text(remote("pwd")?)?.trim() == "/home",
            "unexpected storage login root",
        )?;
        remote("mkdir -p borg")?;
    } else {
        check_access(&remote, &req, work)?;
    }
    let present = text(remote("ls borg")?)?
        .split_whitespace()
        .any(|entry| entry == repo);
    let observed = present
        .then(|| storage_config(&remote, &path))
        .transpose()?;
    if adopting {
        require(
            observed.as_deref() == Some(s(&req["existing"])?),
            "adoption target changed",
        )?;
    }
    bind_intent(&state, &req, observed.as_deref())?;
    if managed {
        maintenance::update(cfg, &req, work, None, Some(s(&req["writer"])?))?;
        check_access(&remote, &req, work)?;
    }
    fresh(&req)?;
    send(
        writer,
        &signed(
            "authorize",
            &json!({"request":req,"observed":observed}),
            &signing,
        )?,
    )?;
    let ready = receive(reader)?;
    fields(&ready, "repository pending")?;
    let repository = hexid(s(&ready["repository"])?, 64)?;
    let pending = ready["pending"].as_bool().ok_or("invalid probe state")?;
    require(
        storage_config(&remote, &path)? == repository
            && observed.as_deref().is_none_or(|id| id == repository),
        "storage configuration mismatch",
    )?;
    let current = transaction(&remote, &path)?;
    let before = transaction_baseline(&state, &req, repository, pending, current)?;
    let identity = Zeroizing::new(run(&mut Command::new("age-keygen"), b"")?);
    let recipient = text(run(Command::new("age-keygen").arg("-y"), &identity)?)?;
    let recipient = recipient.trim();
    valid("age1pq1[a-z0-9]{1952}", recipient)?;
    let mut baseline =
        json!({"request":req,"repository":repository,"before":before,"recipient":recipient});
    send(writer, &signed("baseline", &baseline, &signing)?)?;
    let packet = receive(reader)?;
    fields(&packet, "ciphertext")?;
    let encrypted = work.join("escrow.age");
    fs::write(&encrypted, s(&packet["ciphertext"])?)?;
    let plaintext = Zeroizing::new(run(
        Command::new("age").args(["-d", "-i", "-"]).arg(encrypted),
        &identity,
    )?);
    drop(identity);
    let proof = decode(plaintext.as_slice())?;
    drop(plaintext);
    fields(&proof, "archive archive_id password key")?;
    fresh(&req)?;
    let archive = hexid(s(&proof["archive_id"])?, 64)?;
    if adopting {
        recovery::point_timestamp(&req, s(&proof["archive"])?)?;
    } else {
        require(
            proof["archive"] == probe(&req)?,
            "wrong verification archive",
        )?;
    }
    hexid(s(&proof["password"])?, 64)?;
    require(
        s(&proof["key"])?.starts_with(&format!("BORG_KEY {repository}\n")),
        "incorrect exported key",
    )?;
    let after = transaction(&remote, &path)?;
    require(
        after > before && storage_config(&remote, &path)? == repository,
        "no independent append-only transaction observed",
    )?;
    check_access(&remote, &req, work)?;
    println!("Verified exact authorization, restricted access and transaction advance.");
    let item = json!({
        "schema":1,
        "host":trust["host"],
        "service":service,
        "service_id":service_id,
        "kind":req["kind"],
        "source":req["source"],
        "repository":repository,
        "url":url(&req)?,
        "absolute_path":format!("/home/{path}"),"pin23":trust["pin23"],
        "remote":"borg-1.4",
        "encryption":"repokey-blake2",
        "maintenance_item":cfg["maintenanceItem"],
        "password":proof["password"],
        "key":proof["key"],
        "instructions":"Verify the repository ID and use the paired image and data via docs/restore.md"
    });
    let (id, saved) = vault::store_item(vault, &format!("Incus Borg {service_id}"), &item, &state)?;
    verify_recovery(work, &transport, &req, &saved, &proof, &remote)?;
    check_access(&remote, &req, work)?;
    require(
        transaction(&remote, &path)? == after,
        "concurrent writer detected",
    )?;
    fresh(&req)?;
    baseline["archive"] = json!(archive);
    baseline["after"] = json!(after);
    baseline["item"] = json!(id);
    baseline["issued"] = json!(now());
    let envelope = signed("receipt", &baseline, &signing)?;
    save(&state.join("receipt.json"), &envelope)?;
    send(writer, &envelope)?;
    require(
        receive(reader)? == json!({"verified":repository}),
        "host confirmation missing",
    )?;
    println!(
        "Escrow readback and recovery verified.{}",
        if managed {
            ""
        } else {
            " Check activation on the host."
        }
    );
    Ok((managed && !adopting).then(|| service_id.to_owned()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_upload_cannot_reset_baseline_or_change_identity() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let mut req = json!({"id":"a","name":"app","writer":"k","operation":"first","trust":{},"existing":null});
        assert!(bind_intent(dir, &req, Some("repo")).is_err());
        bind_intent(dir, &req, None)?;
        bind_intent(dir, &req, Some("repo"))?;
        assert!(transaction_baseline(dir, &req, "repo", true, 2).is_err());
        assert_eq!(transaction_baseline(dir, &req, "repo", false, 2)?, 2);
        assert_eq!(transaction_baseline(dir, &req, "repo", true, 3)?, 2);
        assert!(transaction_baseline(dir, &req, "repo", true, 1).is_err());
        assert!(transaction_baseline(dir, &req, "other", true, 3).is_err());
        req["operation"] = json!("second");
        assert!(bind_intent(dir, &req, Some("repo")).is_err());
        assert!(transaction_baseline(dir, &req, "repo", true, 3).is_err());
        Ok(())
    }
}
