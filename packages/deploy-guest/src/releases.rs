use super::*;

pub(super) fn version(s: &str) -> Result<[u64; 3]> {
    let mut parts = s.split('.');
    let mut result = [0; 3];
    for value in &mut result {
        let field = parts.next().ok_or("missing release version component")?;
        *value = field.parse()?;
        require(field == value.to_string(), "noncanonical release version")?;
    }
    require(parts.next().is_none(), "expected MAJOR.MINOR.PATCH")?;
    Ok(result)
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

pub(super) fn preflight(config: &Config, project: &str, prepared: &PreparedImport) -> Result<()> {
    latest(&inventory(project)?, &config.repository, prepared)?;
    Ok(())
}

pub(super) fn publish(config: &Config, project: &str, prepared: PreparedImport) -> Result<()> {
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
        Some(old) if old["target"] != target => execute(incus(project).args([
            "query",
            "-X",
            "PUT",
            "-d",
            &json!({"target":target}).to_string(),
            &format!("/1.0/images/aliases/{alias}?project={project}"),
        ]))?,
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
    let images = inventory("prod")?;
    let mut page = 1;
    let mut failed = false;
    loop {
        let response = json_output(&mut gh(
            config,
            &format!("actions/artifacts?per_page=100&page={page}"),
        )?)?;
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
            let info = json_output(&mut gh(config, &format!("actions/runs/{run_id}"))?)?;
            // A manual build on a later commit can still carry the same VERSION.
            // Only CI push releases are eligible for unattended publication.
            if info["event"] != "push" || run_revision(&info).ok() != Some(revision) {
                continue;
            }
            if let Err(error) =
                super::run(vec!["import".into(), "prod".into(), run_id, kind.into()])
            {
                eprintln!("sync failed for {kind} {number}: {error}");
                failed = true;
            }
        }
        if artifacts.len() < 100 {
            break;
        }
        page += 1;
    }
    require(!failed, "some releases could not be imported")
}

#[cfg(test)]
mod tests {
    use super::*;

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
