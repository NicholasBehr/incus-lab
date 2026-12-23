use super::*;

use backup_guests::journal::{JournalStore, Phase};
use backup_guests::lifecycle::upgrade::version;

const JOURNALS: &str = "/var/lib/incus-backup/journals";

// Image publication can only add retained images and update catalog metadata.
// Serialize it with guest operations, but never create or clear guest recovery
// markers here. An interrupted publication can be retried against live inventory.
fn catalog_lock(root: &Path) -> Result<JournalStore> {
    let store = JournalStore::open_with_wait(root, true)?;
    store.require_no_lifecycle()?;
    require(
        store
            .pending()?
            .iter()
            .all(|point| matches!(point.phase, Phase::Cleaned | Phase::Abandoned)),
        "image publication refused while recovery points are pending",
    )?;
    Ok(store)
}

pub(super) fn release<'a>(artifact: &'a str, revision: &str) -> Result<(&'a str, &'a str)> {
    require(hex(revision, &[40, 64]), "invalid release revision")?;
    let (kind, number) = artifact
        .strip_suffix(&format!("-{}", &revision[..8]))
        .and_then(|s| s.rsplit_once('-'))
        .ok_or("expected service-version-shortsha")?;
    require(name(kind), "invalid service name")?;
    version(number)?;
    Ok((kind, number))
}

pub(super) fn fingerprint(directory: &Path, metadata: &str) -> Result<String> {
    let mut child = cmd("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let stream = (|| -> Result<()> {
        let mut stdin = child.stdin.take().ok_or("missing hash input")?;
        for part in [metadata, "rootfs.tar.xz"] {
            std::io::copy(&mut File::open(directory.join(part))?, &mut stdin)?;
        }
        Ok(())
    })();
    let result = child.wait_with_output()?;
    stream?;
    let text = String::from_utf8(result.stdout)?;
    let hash = text
        .split_whitespace()
        .next()
        .ok_or("missing image fingerprint")?;
    require(
        result.status.success() && hex(hash, &[64]),
        "image hash failed",
    )?;
    Ok(hash.into())
}

fn retained(image: &Value) -> Result<()> {
    require(
        image["type"] == "container"
            && image["cached"] == false
            && image["auto_update"] == false
            && image["expires_at"] == "0001-01-01T00:00:00Z",
        "expected a retained, non-updating container image",
    )
}

fn inventory(project: &str) -> Result<Vec<Value>> {
    Ok(serde_json::from_value(query(
        project,
        "images?recursion=1",
    )?)?)
}

// Compare again inside the lifecycle lock, including imports staged concurrently.
fn latest(images: &[Value], repository: &str, prepared: &PreparedImport) -> Result<String> {
    let incoming = version(&prepared.version)?;
    let mut highest = incoming;
    let mut target = prepared.fingerprint.clone();
    for image in images {
        let props = &image["properties"];
        let same = image["fingerprint"] == prepared.fingerprint;
        if !same
            && (props["user.service.repository"] != repository
                || props["user.service.kind"] != prepared.kind
                || props["user.service.version"].is_null())
        {
            continue;
        }
        retained(image)?;
        let number = version(
            props["user.service.version"]
                .as_str()
                .ok_or("unversioned image collision")?,
        )?;
        let hash = image["fingerprint"].as_str().ok_or("missing fingerprint")?;
        require(hex(hash, &[64]), "invalid fingerprint")?;
        if same || number == incoming {
            require(
                same && props["user.service.repository"] == repository
                    && props["user.service.kind"] == prepared.kind
                    && props["user.service.revision"] == prepared.revision
                    && props["user.service.version"] == prepared.version,
                "release conflicts with existing image provenance or fingerprint",
            )?;
        }
        if number > highest {
            highest = number;
            target = hash.into();
        }
    }
    Ok(target)
}

pub(super) fn import(config: &Config, project: &str, run: &str, kind: Option<&str>) -> Result<()> {
    // Check before any expensive network work, then release the lock while
    // downloading. Never rely on a pre-download check for publication.
    drop(catalog_lock(Path::new(JOURNALS))?);
    let temp = Temp::new()?;
    let prepared = prepare_import(config, run, kind, &temp)?;
    let guard = catalog_lock(Path::new(JOURNALS))?;
    // If the supervisor dies during an Incus write, keep the exclusion until
    // that child exits. Fetch helpers never inherit the lock.
    guard.inherit_lock()?;
    let current = backup_guests::lifecycle::config()?;
    require(
        current.repository == config.repository
            && current.checkout == config.checkout
            && current.fetch_user == config.fetch_user
            && current.sync_kinds == config.sync_kinds,
        "host release policy changed during import; retry",
    )?;
    release_contract(
        &current,
        &prepared.kind,
        &prepared.revision,
        &prepared.version,
    )?;
    publish(&current, project, prepared)
}

fn update_alias(project: &str, alias: &str, target: &str) -> Command {
    // incus query rejects --project. Scope this request in the URL only.
    let mut command = cmd("incus");
    command.args([
        "--force-local",
        "query",
        "-X",
        "PUT",
        "-d",
        &json!({"target":target}).to_string(),
        &format!("/1.0/images/aliases/{alias}?project={project}"),
    ]);
    command
}

fn publish(config: &Config, project: &str, prepared: PreparedImport) -> Result<()> {
    let images = inventory(project)?;
    let target = latest(&images, &config.repository, &prepared)?;
    let PreparedImport {
        directory,
        kind,
        revision,
        metadata,
        version,
        fingerprint,
        artifact_id,
    } = prepared;
    let alias = format!("{kind}-latest");
    let aliases = query(project, "images/aliases?recursion=1")?;
    let existing = aliases
        .as_array()
        .ok_or("invalid aliases")?
        .iter()
        .find(|a| a["name"] == alias);
    if let Some(old) = existing {
        require(
            images.iter().any(|i| {
                i["fingerprint"] == old["target"]
                    && i["properties"]["user.service.repository"] == config.repository
                    && i["properties"]["user.service.kind"] == kind
                    && i["properties"]["user.service.version"].is_string()
            }),
            "latest alias belongs to an unmanaged image",
        )?;
    }
    if !images.iter().any(|i| i["fingerprint"] == fingerprint) {
        let size = directory
            .join(&metadata)
            .metadata()?
            .len()
            .checked_add(directory.join("rootfs.tar.xz").metadata()?.len())
            .ok_or("image size overflow")?;
        let free = download::available(Path::new("/var/lib/incus/images"))?;
        require(
            free.saturating_sub(2 << 30) >= size,
            "insufficient Incus image space, preserve 2 GiB headroom",
        )?;
        execute(
            incus(project)
                .args(["image", "import"])
                .arg(directory.join(metadata))
                .arg(directory.join("rootfs.tar.xz")),
        )?;
    }
    let image = query(project, &format!("images/{fingerprint}"))?;
    retained(&image)?;
    require(
        image["fingerprint"] == fingerprint,
        "imported image fingerprint mismatch",
    )?;
    let mut set = incus(project);
    set.args(["image", "set-property", &fingerprint]);
    for (key, value) in [
        ("kind", &kind),
        ("version", &version),
        ("revision", &revision),
        ("repository", &config.repository),
    ] {
        let property = format!("user.service.{key}");
        let old = &image["properties"][&property];
        require(
            old.is_null() || old == value.as_str(),
            "conflicting embedded provenance",
        )?;
        set.arg(format!("{property}={value}"));
    }
    execute(set.arg(format!("description={kind}-{version}-{}", &revision[..8])))?;
    match existing {
        None => execute(incus(project).args(["image", "alias", "create", &alias, &target]))?,
        Some(old) if old["target"] != target => {
            execute(&mut update_alias(project, &alias, &target))?
        }
        _ => {}
    }
    require(
        resolve_image(project, &alias)? == target,
        "latest alias verification failed",
    )?;
    // Only mark this artifact complete once the alias has been verified.
    execute(incus(project).args([
        "image",
        "set-property",
        &fingerprint,
        &format!("user.service.artifact-{artifact_id}=verified"),
    ]))?;
    // An older import must never return a reference to a different release.
    println!(
        "{}",
        if target == fingerprint {
            alias
        } else {
            fingerprint
        }
    );
    Ok(())
}

pub(super) fn sync(config: &Config) -> Result<()> {
    drop(catalog_lock(Path::new(JOURNALS))?);
    let images = inventory("prod")?;
    let mut page = 1;
    loop {
        let response = download::metadata(
            config,
            &format!("actions/artifacts?per_page=100&page={page}"),
        )?;
        let artifacts = response["artifacts"]
            .as_array()
            .ok_or("missing artifacts")?;
        for artifact in artifacts {
            let run = &artifact["workflow_run"];
            if artifact["expired"] != false || run["head_branch"] != "main" {
                continue;
            }
            let revision = run["head_sha"].as_str().unwrap_or_default();
            let Ok((kind, number)) =
                release(artifact["name"].as_str().unwrap_or_default(), revision)
            else {
                continue;
            };
            if config
                .sync_kinds
                .as_ref()
                .is_some_and(|kinds| !kinds.contains(kind))
            {
                continue;
            }
            let id = artifact["id"]
                .as_u64()
                .ok_or("invalid artifact ID")?
                .to_string();
            if images.iter().any(|image| {
                let p = &image["properties"];
                p["user.service.repository"] == config.repository
                    && p["user.service.kind"] == kind
                    && p["user.service.version"] == number
                    && p["user.service.revision"] == revision
                    && p[format!("user.service.artifact-{id}")] == "verified"
                    && retained(image).is_ok()
            }) {
                continue;
            }
            let run_id = run["id"].as_u64().ok_or("invalid run ID")?.to_string();
            let info = download::metadata(config, &format!("actions/runs/{run_id}"))?;
            // A manual build on a later commit can still carry the same VERSION.
            // Only CI push releases are eligible for unattended publication.
            if info["event"] != "push" || run_revision(&info).ok() != Some(revision) {
                continue;
            }
            import(config, "prod", &run_id, Some(kind)).map_err(|error| {
                format!("sync stopped at {kind} {number} (run {run_id}): {error}")
            })?;
        }
        if artifacts.len() < 100 {
            break;
        }
        page += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_put_scopes_only_the_url() {
        for project in ["test", "prod"] {
            let command = update_alias(project, "nextcloud-latest", "abcd");
            assert_eq!(
                command.get_args().collect::<Vec<_>>(),
                [
                    "--force-local",
                    "query",
                    "-X",
                    "PUT",
                    "-d",
                    r#"{"target":"abcd"}"#,
                    &format!("/1.0/images/aliases/nextcloud-latest?project={project}")
                ]
            );
        }
    }

    #[test]
    fn catalog_excludes_guest_changes_and_preserves_intervening_markers() {
        let work = Temp(std::env::temp_dir().join(format!(
            "catalog-test-{}-{}",
            std::process::id(),
            stamp().unwrap()
        )));
        let root = &work.0;
        let guard = catalog_lock(root).unwrap();
        assert!(JournalStore::open(root).is_err());
        drop(guard);
        assert!(!root.join(".lifecycle").exists());
        let guest = JournalStore::open_with_wait(root, true).unwrap();
        guest.begin_lifecycle("blocked-upgrade", &[]).unwrap();
        drop(guest);
        assert!(catalog_lock(root)
            .err()
            .unwrap()
            .to_string()
            .contains("blocked-upgrade"));
        assert!(root.join(".lifecycle").is_file());
    }

    fn staged() -> PreparedImport {
        PreparedImport {
            directory: PathBuf::new(),
            kind: "immich".into(),
            revision: "a".repeat(40),
            metadata: "metadata.tar.xz".into(),
            version: "1.9.0".into(),
            fingerprint: "b".repeat(64),
            artifact_id: 42,
        }
    }

    fn image(number: &str, hash: &str) -> Value {
        json!({"type":"container","auto_update":false,"cached":false,
            "expires_at":"0001-01-01T00:00:00Z","fingerprint":hash,
            "properties":{"user.service.kind":"immich","user.service.repository":"fixture",
            "user.service.revision":"a".repeat(40),"user.service.version":number}})
    }

    #[test]
    fn orders_numerically_and_accepts_identical_reimports() {
        let release = staged();
        let mut images = vec![image("1.9.0", &release.fingerprint)];
        assert_eq!(
            latest(&images, "fixture", &release).unwrap(),
            release.fingerprint
        );
        images.push(image("1.10.0", &"c".repeat(64)));
        images.push(image("1.8.1", &"d".repeat(64)));
        assert_eq!(
            latest(&images, "fixture", &release).unwrap(),
            "c".repeat(64)
        );
    }

    #[test]
    fn rejects_version_reuse_and_foreign_fingerprints() {
        let release = staged();
        assert!(latest(&[image("1.9.0", &"c".repeat(64))], "fixture", &release).is_err());
        assert!(latest(&[image("1.9.0", &release.fingerprint)], "another", &release).is_err());
        assert!(latest(&[image("1.9.1", &release.fingerprint)], "fixture", &release).is_err());
    }
}
