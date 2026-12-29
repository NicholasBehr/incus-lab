mod download;
mod mirrors;
mod releases;
mod remove;
mod sync;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use backup_guests::{
    lifecycle::*,
    local::BackupSource,
    progress::{emit, Event},
};
fn image_alias(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn resolve_image(project: &str, reference: &str) -> Result<String> {
    if hex(reference, &[64]) {
        return Ok(reference.into());
    }
    require(
        image_alias(reference),
        "use a local image alias or full immutable fingerprint",
    )?;
    let alias = query(project, &format!("images/aliases/{reference}"))?;
    require(
        alias["name"] == reference,
        "image alias response does not match the requested alias",
    )?;
    let fingerprint = alias["target"]
        .as_str()
        .ok_or("image alias has no fingerprint")?;
    require(
        hex(fingerprint, &[64]),
        "image alias has an invalid target fingerprint",
    )?;
    progress(&format!(
        "resolved image {reference} to {fingerprint}; this operation is pinned to that fingerprint"
    ));
    Ok(fingerprint.into())
}
fn sha256(path: &Path) -> Result<String> {
    let bytes = output(cmd("sha256sum").arg(path))?;
    let text = String::from_utf8(bytes)?;
    let hash = text.split_whitespace().next().ok_or("missing checksum")?;
    require(hex(hash, &[64]), "invalid checksum output")?;
    Ok(hash.into())
}
fn fields(text: &str) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for line in text.lines() {
        let (k, v) = line.split_once('=').ok_or("invalid release field")?;
        require(
            result.insert(k.into(), v.into()).is_none(),
            "duplicate release field",
        )?;
    }
    Ok(result)
}
fn archive_files(list: &str) -> Result<BTreeSet<String>> {
    let mut entries = BTreeSet::new();
    for file in list.lines() {
        require(
            [
                "metadata.tar.gz",
                "metadata.tar.xz",
                "rootfs.tar.xz",
                "source-revision.txt",
                "flake.lock",
                "release.txt",
                "SHA256SUMS",
            ]
            .contains(&file)
                && entries.insert(file.into()),
            "artifact contains an unexpected or duplicate path",
        )?;
    }
    require(
        entries.len() == 6
            && entries.contains("rootfs.tar.xz")
            && entries.contains("SHA256SUMS")
            && entries.contains("source-revision.txt")
            && entries.contains("flake.lock")
            && entries.contains("release.txt"),
        "artifact file set is incomplete",
    )?;
    Ok(entries)
}
fn run_revision(run: &Value) -> Result<&str> {
    require(
        run["conclusion"] == "success"
            && run["status"] == "completed"
            && run["head_branch"] == "main"
            && run["path"] == ".github/workflows/ci.yml"
            && run["event"] == "push",
        "run must be a successful CI push from main",
    )?;
    let rev = run["head_sha"]
        .as_str()
        .ok_or("run has no source revision")?;
    require(hex(rev, &[40, 64]), "invalid source revision")?;
    Ok(rev)
}
fn checksums(text: &str, expected: &BTreeSet<String>) -> Result<BTreeMap<String, String>> {
    let mut sums = BTreeMap::new();
    for line in text.lines() {
        let (hash, file) = line.split_once("  ").ok_or("invalid SHA256SUMS line")?;
        require(
            hex(hash, &[64])
                && file != "SHA256SUMS"
                && expected.contains(file)
                && sums.insert(file.into(), hash.into()).is_none(),
            "invalid, duplicate or unexpected checksum",
        )?;
    }
    require(sums.len() + 1 == expected.len(), "missing file checksums")?;
    Ok(sums)
}
struct PreparedImport {
    directory: PathBuf,
    kind: String,
    revision: String,
    metadata: String,
    version: String,
    fingerprint: String,
    artifact_id: u64,
}

fn release_contract(config: &Config, kind: &str, revision: &str, version: &str) -> Result<()> {
    let contract = spec(config, kind, revision)?; // Exact Git definition must already be available locally.
    let source_version = String::from_utf8(output(
        as_user(config, "git")?
            .arg("-C")
            .arg(&config.checkout)
            .args(["show", &format!("{revision}:guests/{kind}/VERSION")]),
    )?)?;
    require(
        source_version.strip_suffix('\n').unwrap_or(&source_version) == version,
        "version differs from Git",
    )?;
    require(
        contract.instance_type == "container",
        "release artifacts must be container images",
    )
}

struct Run {
    revision: String,
    items: Vec<Value>,
}

fn load_run(config: &Config, run_id: u64, info: &Value) -> Result<Run> {
    let revision = run_revision(info)?;
    require(
        info["id"] == run_id
            && info["repository"]["full_name"] == config.repository
            && info["head_repository"]["full_name"] == config.repository,
        "GitHub run identity mismatch",
    )?;
    let artifacts = download::metadata(
        config,
        &format!("actions/runs/{run_id}/artifacts?per_page=100"),
    )?;
    let items = artifacts["artifacts"]
        .as_array()
        .ok_or("missing artifacts")?;
    require(
        artifacts["total_count"].as_u64() == Some(items.len() as u64),
        "artifact pagination is unsupported",
    )?;
    Ok(Run {
        revision: revision.into(),
        items: items.clone(),
    })
}

#[derive(Clone)]
struct Release {
    run_id: u64,
    revision: String,
    kind: String,
    version: String,
    id: u64,
    digest: String,
    size: Option<u64>,
    assets: Vec<(u64, u64)>,
    checksums: Option<String>,
}
impl Run {
    fn select(&self, run_id: u64, guest: Option<&str>) -> Result<Release> {
        let mut matches = self.items.iter().filter_map(|a| {
            let (kind, version) = releases::release(a["name"].as_str()?, &self.revision).ok()?;
            (a["expired"] == false && guest.is_none_or(|g| g == kind)).then_some((a, kind, version))
        });
        let missing = "expected one unexpired release; specify a service for multi-guest runs";
        let (artifact, kind, version) = matches.next().ok_or(missing)?;
        require(matches.next().is_none(), missing)?;
        let digest = artifact["digest"]
            .as_str()
            .and_then(|s| s.strip_prefix("sha256:"))
            .filter(|d| hex(d, &[64]))
            .ok_or("invalid GitHub artifact digest")?;
        Ok(Release {
            run_id,
            revision: self.revision.clone(),
            kind: kind.into(),
            version: version.into(),
            id: artifact["id"].as_u64().ok_or("invalid artifact ID")?,
            digest: digest.into(),
            assets: vec![],
            checksums: None,
            size: artifact["size_in_bytes"].as_u64(),
        })
    }
}

fn fetch_revision(config: &Config, revision: &str) -> Result<()> {
    progress(&format!("fetching source revision {revision}"));
    execute(
        as_user(config, "git")?
            .arg("-C")
            .arg(&config.checkout)
            .args([
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "origin",
                revision,
            ]),
    )
}

fn verify(
    config: &Config,
    release: &Release,
    temp: &Temp,
    zip: &Path,
    mut remaining: u64,
) -> Result<PreparedImport> {
    let revision = release.revision.as_str();
    let version = release.version.as_str();
    let kind = release.kind.clone();

    let files = archive_files(&String::from_utf8(output(
        cmd("unzip").arg("-Z1").arg(zip),
    )?)?)?;

    for file in &files {
        // Extract individually to pre-opened files: never trust ZIP paths/symlinks/modes.
        sync::check()?;
        let mut child = cmd("unzip")
            .arg("-p")
            .arg(zip)
            .arg(file)
            .stdout(Stdio::piped())
            .spawn()?;
        let extraction = (|| -> Result<()> {
            use std::io::Read;
            let mut input = child
                .stdout
                .take()
                .ok_or("missing unzip output")?
                .take(remaining + 1);
            let mut output = File::create(temp.0.join(file))?;
            let written = std::io::copy(&mut input, &mut output)?;
            remaining = remaining
                .checked_sub(written)
                .ok_or("artifact exceeded extraction budget")?;
            Ok(())
        })();
        let status = child.wait()?;
        extraction?;
        require(status.success(), "artifact extraction failed")?;
    }

    let sums = temp.0.join("SHA256SUMS");
    require(
        sums.metadata()?.len() <= 4096,
        "oversized guest checksum manifest",
    )?;
    if let Some(expected) = &release.checksums {
        require(
            &sha256(&sums)? == expected,
            "mirrored checksum manifest changed",
        )?;
    }
    let sums = fs::read_to_string(sums)?;
    service_manager::release::guest(
        &mut as_user(config, "gh")?,
        &config.repository,
        revision,
        release.run_id,
        sums.as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    for (file, hash) in checksums(&sums, &files)? {
        require(
            sha256(&temp.0.join(file))? == hash,
            "release checksum mismatch",
        )?;
    }
    require(
        fs::read_to_string(temp.0.join("source-revision.txt"))?.trim() == revision,
        "artifact revision differs from workflow revision",
    )?;
    let declaration = fields(&fs::read_to_string(temp.0.join("release.txt"))?)?;
    let metadata = declaration.get("metadata").ok_or("missing metadata name")?;
    require(
        declaration.len() == 5
            && declaration.get("version").map(String::as_str) == Some(version)
            && declaration.get("guest").map(String::as_str) == Some(kind.as_str())
            && declaration.get("project").map(String::as_str) == Some("runtime")
            && declaration.get("payload").map(String::as_str) == Some("rootfs.tar.xz")
            && ["metadata.tar.gz", "metadata.tar.xz"].contains(&metadata.as_str())
            && files.contains(metadata),
        "unsupported release declaration",
    )?;
    let embedded = output(
        cmd("tar")
            .arg("-xOf")
            .arg(temp.0.join(metadata))
            .arg("./service-source-revision"),
    )?;
    require(
        String::from_utf8(embedded)?.trim() == revision,
        "image metadata lacks the matching source pin",
    )?;
    Ok(PreparedImport {
        directory: temp.0.clone(),
        kind,
        revision: revision.into(),
        metadata: metadata.clone(),
        version: version.into(),
        fingerprint: releases::fingerprint(&temp.0, metadata)?,
        artifact_id: release.id,
    })
}

fn preflight_create(
    config: &Config,
    project: &str,
    name: &str,
    fingerprint: &str,
) -> Result<(Spec, String, String)> {
    let (spec, kind, revision) = timed(
        &format!("reading local image definition for {project}/{name}"),
        || image_spec(config, project, fingerprint),
    )?;
    progress(&format!(
        "creating {project}/{name} from {kind} revision {revision}"
    ));
    require(
        query(project, &format!("profiles/{}", spec.profile))?["name"] == spec.profile,
        "required profile unavailable",
    )?;
    storage::pools(project, &spec.volumes)?;
    storage::check_create(project, &spec)?;
    spec.check_render_host(project)?;
    // Listing positively establishes absence; a permission/network error cannot mean "new".
    let instances = query(project, "instances")?;
    require(
        !instances
            .as_array()
            .ok_or("invalid instances list")?
            .iter()
            .any(|v| {
                v.as_str()
                    .is_some_and(|s| s.split('?').next() == Some(&format!("/1.0/instances/{name}")))
            }),
        "instance already exists",
    )?;
    for (role, volume) in &spec.volumes {
        storage::absent(project, &volume.pool, &format!("{name}-{role}"))?;
    }
    Ok((spec, kind, revision))
}
fn create(config: &Config, project: &str, name: &str, fingerprint: &str) -> Result<()> {
    let (spec, kind, revision) = preflight_create(config, project, name, fingerprint)?;
    for (role, volume) in &spec.volumes {
        execute(incus(project).args([
            "storage",
            "volume",
            "create",
            &volume.pool,
            &format!("{name}-{role}"),
            "--type",
            "filesystem",
            "zfs.block_mode=false",
            "zfs.use_refquota=false",
            &format!("size={}", volume.size),
        ]))?;
    }
    timed(
        &format!("initializing Incus root for {project}/{name}"),
        || {
            let mut init = incus(project);
            init.args([
                "init",
                fingerprint,
                name,
                "--profile",
                &spec.profile,
                "-d",
                "root,pool=fast",
                "-d",
                &format!("root,size={}", spec.root_size),
                "-c",
                "security.guestapi=true",
                "-c",
                "snapshots.schedule=",
                "-c",
                &format!("limits.cpu={}", spec.cpu),
                "-c",
                &format!("limits.memory={}", spec.memory),
                "-c",
                &format!("user.service.project={project}"),
                "-c",
                &format!("user.service.kind={kind}"),
            ]);
            if spec.instance_type == "container" {
                init.args([
                    "-c",
                    "security.privileged=false",
                    "-c",
                    &format!("security.nesting={}", spec.nesting),
                ]);
            } else {
                init.arg("--vm");
            }
            spec.set_data_policy(&mut init);
            execute(&mut init)
        },
    )?;
    spec.attach_render_device(project, name)?;
    for (role, volume) in &spec.volumes {
        let mut disk = incus(project);
        disk.args([
            "config",
            "device",
            "add",
            name,
            role,
            "disk",
            &format!("pool={}", volume.pool),
            &format!("source={name}-{role}"),
            &format!("path=/{role}"),
        ]);
        if spec.instance_type == "virtual-machine" {
            disk.arg("io.bus=virtiofs");
        }
        execute(&mut disk)?;
    }
    instance(project, name, &spec)?;
    timed(&format!("starting {project}/{name}"), || {
        execute(incus(project).args(["start", name]))
    })?;
    progress(&format!(
        "initializing persistent state for {project}/{name}"
    ));
    // The packaged guard refuses application startup until this empty volume is initialized.
    let mut ready = false;
    for _ in 0..30 {
        if incus(project)
            .args([
                "exec",
                name,
                "--",
                "/run/current-system/sw/bin/test",
                "-x",
                "/run/current-system/sw/bin/guest-state",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    require(ready, "guest state executable did not become available")?;
    execute(incus(project).args([
        "exec",
        name,
        "--",
        "/run/current-system/sw/bin/guest-state",
        "prepare",
        "--initialize",
    ]))?;
    timed(
        &format!("restarting {project}/{name} after initialization"),
        || execute(incus(project).args(["restart", name, "--timeout", "120"])),
    )?;
    timed(&format!("checking health of {project}/{name}"), || {
        healthy(project, name, &spec)
    })?;
    set(
        project,
        name,
        &[format!("user.service.revision={revision}")],
    )?;
    println!("Created {project}/{name} from image {fingerprint} (revision {revision}); enroll credentials with enroll-service in its console.");
    Ok(())
}
#[derive(Debug)]
struct PendingSetup;
impl std::fmt::Display for PendingSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("operator action pending")
    }
}
impl std::error::Error for PendingSetup {}

#[derive(Clone, Copy, PartialEq)]
enum Capture {
    Create,
    Resume,
    Upgrade,
}

// Only retry the read-only aggregate check. A fresh create normally still
// needs operator enrollment. Resume also runs after interactive setup.
fn enrollment_ready(name: &str, capture: Capture) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut waiting = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = remaining.as_secs().clamp(1, 20).to_string();
        let result = cmd("timeout")
            .args([
                "-k",
                "2",
                &timeout,
                "incus",
                "--force-local",
                "--project",
                "prod",
                "exec",
                name,
                "--",
                "/run/current-system/sw/bin/enroll-service",
                "status",
            ])
            .output()?;
        if result.status.success() {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if capture != Capture::Resume || remaining <= Duration::from_secs(2) {
            let reason = enrollment_failure(result.status.code(), &result.stdout, &result.stderr);
            println!("Recovery point verified. Guest setup unconfirmed for {name}. {reason}");
            println!("Check deploy status {name} --details and run enroll-service status in the guest. Use deploy setup {name} if credentials are missing.");
            return Err(PendingSetup.into());
        }
        if !waiting {
            println!(
                "Recovery point verified. Waiting for guest enrollment on {name} (up to 60s)."
            );
            waiting = true;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

// Guest output can contain secrets or host console protocol markers. Report
// known status categories only, including when the guest CLI exits silently.
fn enrollment_failure(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> &'static str {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    if matches!(code, Some(124 | 137)) {
        "Enrollment status timed out."
    } else if out.contains(": not enrolled") || err.contains(": enrollment needed") {
        "A required credential is not enrolled."
    } else if out.contains(": invalid state directory") {
        "A credential state directory is invalid."
    } else if out.contains("is offline") || out.contains("is unavailable") {
        "A credential provider is offline or unavailable."
    } else if err.contains("systemctl is-active") {
        "A required guest service is not active."
    } else {
        "The guest enrollment status check failed."
    }
}

fn finish(name: &str, capture: Capture) -> Result<()> {
    let upgraded = capture == Capture::Upgrade;
    println!(
        "Requesting a verified recovery point for {name}. A running service will briefly stop."
    );
    let mut command = cmd("backup-guests");
    if upgraded {
        emit(name, Event::Phase("Post-upgrade backup".into()));
        if let Some(dir) = std::env::var_os("BACKUP_PROGRESS_DIR") {
            command.env("BACKUP_PROGRESS_DIR", dir);
        }
        command.args(["post-rotation-capture", name]);
    } else {
        command.args(["run", name, "--yes", "--wait"]);
    }
    execute(&mut command)
        .map_err(|e|format!("Deployment exists but its new recovery point is unconfirmed. Inspect backup status {name}, then deploy resume {name}. {e}"))?;
    if upgraded {
        println!("Recovery point verified for {name}.");
        return Ok(());
    }
    let current = query("prod", &format!("instances/{name}"))?;
    if current["status"] == "Running" {
        let source = BackupSource::read(&current)?;
        let (spec, _, _) = image_spec(&config()?, "prod", &source.image)?;
        healthy("prod", name, &spec)?;
        enrollment_ready(name, capture)?;
    }
    println!("Recovery point verified for {name}.");
    Ok(())
}
fn run(args: Vec<String>) -> Result<()> {
    run_with_review(args, None)
}

fn run_with_review(mut args: Vec<String>, reviewed: Option<&str>) -> Result<()> {
    require(
        unsafe { libc::geteuid() } == 0,
        "run deploy-guest as root on the Incus host",
    )?;
    if let [action, project, service] = args.as_slice() {
        if action == "health" && project == "prod" && name(service) {
            let current = query(project, &format!("instances/{service}"))?;
            let source = BackupSource::read(&current)?;
            let (spec, kind, revision) = image_spec(&config()?, project, &source.image)?;
            require(
                current["config"]["user.service.kind"] == kind
                    && current["config"]["user.service.revision"] == revision
                    && current["status"] == "Running",
                "live service differs from the pinned release",
            )?;
            instance(project, service, &spec)?;
            healthy(project, service, &spec)?;
            println!("Application health checks passed for {service}");
            return Ok(());
        }
    }
    if let [action, project, service, target] = args.as_slice() {
        if action == "upgrade-path" && project == "prod" {
            let (review, summary) = upgrade::Review::new(&config()?, service, target)?;
            println!("{}", json!({"review":review,"summary":summary}));
            return Ok(());
        }
    }
    if args == ["--apply-upgrade"] {
        let review: upgrade::Review = serde_json::from_reader(std::io::stdin().lock())?;
        return review.execute(&config()?, |step, token| {
            emit(
                &review.service,
                Event::Phase(format!("Review {}", step.version)),
            );
            run_with_review(
                vec![
                    "upgrade".into(),
                    "prod".into(),
                    review.service.clone(),
                    step.image.clone(),
                ],
                Some(token),
            )
        });
    }
    if args == ["sync", "prod"] {
        return sync::run(&config()?);
    }
    let locked = args.first().is_some_and(|s| s == "--locked");
    if locked {
        args.remove(0);
    }
    let backup_source: Option<BackupSource> =
        if locked && args.first().is_some_and(|s| s == "--backup-source") {
            require(args.len() >= 2, "missing internal backup source")?;
            args.remove(0);
            Some(serde_json::from_str(&args.remove(0))?)
        } else {
            None
        };
    let approval = if locked && args.first().is_some_and(|s| s == "--approval") {
        require(args.len() >= 2, "missing internal approval")?;
        args.remove(0);
        let token = args.remove(0);
        require(hex(&token, &[64]), "invalid internal approval")?;
        Some(token)
    } else {
        None
    };
    if !locked && args.first().is_some_and(|a| a == "cancel") {
        require(
            args.get(1).is_some_and(|p| p == "prod")
                && args.get(2).is_some_and(|n| name(n))
                && (args.len() == 3 || (args.len() == 4 && args[3] == "--plan")),
            "expected cancel prod NAME [--plan]",
        )?;
        return execute(
            cmd("backup-guests")
                .arg("cancel")
                .args(&args[2..])
                .stdin(Stdio::inherit()),
        );
    }
    if !locked && args.first().is_some_and(|a| a == "status") {
        require(
            args.get(1).is_some_and(|p| p == "prod"),
            "expected status prod [NAME] [--json | --details]",
        )?;
        let json = args.last().is_some_and(|a| a == "--json");
        let details = args.last().is_some_and(|a| a == "--details");
        if json || details {
            args.pop();
        }
        require(
            args.len() == 2 || (args.len() == 3 && name(&args[2])),
            "expected status prod [NAME] [--json | --details]",
        )?;
        return execute(
            cmd("backup-guests")
                .arg(if json { "deployment-status" } else { "status" })
                .args(&args[2..])
                .args(details.then_some("--details")),
        );
    }
    let preview = !locked
        && args
            .first()
            .is_some_and(|a| matches!(a.as_str(), "create" | "upgrade" | "remove"))
        && args.last().is_some_and(|a| a == "--plan");
    if preview {
        args.pop();
    }
    let yes_option = args
        .last()
        .filter(|s| matches!(s.as_str(), "--yes-resources" | "--yes-data-loss"))
        .cloned();
    if let Some(option) = &yes_option {
        require(
            !locked
                && args.first().is_some_and(|action| {
                    (action == "upgrade" && option == "--yes-resources")
                        || (action == "remove" && option == "--yes-data-loss")
                }),
            "invalid confirmation option",
        )?;
        args.pop();
    }
    require(args.len() >= 3, HELP)?;
    let action = &args[0];
    let project = &args[1];
    require(
        matches!(project.as_str(), "prod" | "test"),
        "project must be prod or test",
    )?;
    require(
        match action.as_str() {
            "import" => !locked && (args.len() == 3 || (args.len() == 4 && name(&args[3]))),
            "resume" => !locked && project == "prod" && args.len() == 3,
            "remove" => args.len() == 3,
            "create" | "upgrade" => args.len() == 4,
            _ => false,
        },
        "invalid command arguments",
    )?;
    if action == "import" {
        require(
            !args[2].is_empty() && args[2].bytes().all(|b| b.is_ascii_digit()),
            "RUN_ID must be the numeric ID from the GitHub Actions URL",
        )?;
        return releases::import(
            &config()?,
            project,
            &args[2],
            args.get(3).map(String::as_str),
        );
    }
    require(name(&args[2]), "invalid instance name")?;
    let config = config()?;
    if !locked && matches!(action.as_str(), "create" | "upgrade") {
        args[3] = resolve_image(project, &args[3])?;
    }
    let action = &args[0];
    let project = &args[1];
    if !locked {
        let scoped =
            project == "prod" && Path::new("/etc/backup-guests-instances.json").try_exists()?;
        let name = &args[2];
        if preview && action == "upgrade" {
            let (_, summary) = review_root_change(&config, project, name, &args[3], None)?;
            print!("{summary}");
            return Ok(());
        }
        if preview && action == "remove" {
            print!("{}", remove::plan(&config, project, name)?.summary());
            return Ok(());
        }
        if action == "resume" {
            require(scoped, "resume requires per-instance backups")?;
            let state = json_output(cmd("backup-guests").args(["deployment-status", name]))?;
            require(
                state["schema"] == 1 && state["services"][0]["name"] == *name,
                "no matching deployment",
            )?;
            let row = &state["services"][0];
            if let Some(image) = row["image"]
                .as_str()
                .filter(|_| matches!(row["phase"].as_str(), Some("escrow" | "provision")))
            {
                return run(vec![
                    "create".into(),
                    project.clone(),
                    name.clone(),
                    image.into(),
                ]);
            }
            require(
                matches!(row["phase"].as_str(), Some("protected" | "capture")),
                "deployment cannot resume automatically. Inspect deploy status NAME --json",
            )?;
            return finish(name, Capture::Resume);
        }
        if action == "create" && (preview || scoped) {
            let (spec, kind, rev) = preflight_create(&config, project, name, &args[3])?;
            println!("Service  {project}/{name} ({kind}, {})\nRevision {rev}\nImage    {}\nRoot     {}  CPU {}  RAM {}",spec.instance_type,args[3],spec.root_size,spec.cpu,spec.memory);
            for (role, v) in &spec.volumes {
                println!(
                    "/{role}  {} {}{}",
                    v.pool,
                    v.size,
                    if role == "data" && spec.unbacked_data {
                        " (excluded from backup)"
                    } else {
                        ""
                    }
                );
            }
            if scoped {
                let policy = spec
                    .backup
                    .unwrap_or_else(backup_guests::policy::Policy::legacy);
                println!(
                    "Backup   {} {}  {}",
                    policy.mode,
                    policy.windows.join(", "),
                    policy.retention.flags()?.join(" ").replace("--keep-", "")
                );
                println!("Repository  borg/{name}-<12 hex> (assigned on reservation)\nRequires workstation escrow before provisioning. Guest setup starts after bootstrap. The first backup briefly stops the guest.");
                if !preview {
                    let mut reserve = cmd("backup-guests");
                    if std::env::var_os("BACKUP_CONSOLE").is_some() {
                        reserve.env("BACKUP_CONSOLE", "1");
                    }
                    let status = reserve
                        .args(["reserve", name, &args[3]])
                        .stdin(Stdio::inherit())
                        .status()?;
                    if status.code() == Some(3) {
                        return Err(PendingSetup.into());
                    }
                    require(
                        status.success(),
                        "reservation failed. No service provisioned",
                    )?;
                }
            }
            if preview {
                return Ok(());
            }
        }
        let mut lock = cmd("backup-guests");
        lock.arg("with-lock");
        if matches!(action.as_str(), "create" | "upgrade") {
            lock.arg("--wait");
        }
        if action == "create" && scoped {
            lock.args(["--provision", name, &args[3]]);
        }
        let mut expected = None;
        let mut approved = None;
        if action == "remove" {
            let plan = remove::plan(&config, project, &args[2])?;
            confirm_changes(&plan.summary(), "remove", yes_option.is_some())?;
            approved = Some(plan.token()?);
            if project == "prod" {
                expected = Some(plan.source);
                lock.args(["--backup-stopped", &args[2]]);
            }
        }
        if action == "upgrade" {
            emit(name, Event::Phase("Safety backup".into()));
            let (source, token) = prepare_root_change(
                &config,
                project,
                &args[2],
                action,
                &args[3],
                match reviewed {
                    Some(token) => Consent::Reviewed(token),
                    None if yes_option.is_some() => Consent::Explicit,
                    None => Consent::Prompt,
                },
                &mut lock,
            )?;
            expected = source;
            approved = Some(token);
        }
        lock.arg("--").arg(std::env::current_exe()?).arg("--locked");
        if let Some(source) = expected {
            lock.arg("--backup-source")
                .arg(serde_json::to_string(&source)?);
        }
        if let Some(token) = approved {
            lock.arg("--approval").arg(token);
        }
        if action == "upgrade" {
            if let Some(dir) = std::env::var_os("BACKUP_PROGRESS_DIR") {
                lock.env("BACKUP_PROGRESS_DIR", dir);
            }
            emit(name, Event::Phase("Replacing root".into()));
        }
        execute(lock.args(&args))?;
        if scoped && matches!(action.as_str(), "create" | "upgrade") {
            return finish(
                name,
                if action == "upgrade" {
                    Capture::Upgrade
                } else {
                    Capture::Create
                },
            );
        }
        return Ok(());
    }
    require_supervisor()?;
    match action.as_str() {
        "create" => create(&config, project, &args[2], &args[3]),
        "remove" => remove::apply(
            &config,
            project,
            &args[2],
            approval.as_deref(),
            backup_source.as_ref(),
        ),
        "upgrade" => apply_operation(
            &config,
            project,
            &args[2],
            action,
            &args[3],
            Approvals {
                token: approval.as_deref(),
                backup_source: backup_source.as_ref(),
            },
        ),
        _ => unreachable!(),
    }
}
const HELP: &str = "deploy-guest manages live Incus services and root images.

  sync prod
  import PROJECT RUN_ID [SERVICE]
  create PROJECT NAME IMAGE [--plan] [--json]
  status prod [NAME] [--json | --details]
  cancel prod NAME [--plan]
  resume prod NAME [--json]
  health prod NAME
  upgrade PROJECT NAME IMAGE [--plan | --yes-resources]
  remove PROJECT NAME [--plan | --yes-data-loss]

Remove retires the service and preserves off-host history.
Use backup-guests restore PROJECT [NAME [POINT]] to recover a service.";

// Automation must never inherit an interactive prompt. Only emit the
// allowlisted status fields, never guest output or enrollment transcripts.
fn machine(args: &[String]) -> Result<(i32, Value)> {
    require(unsafe { libc::geteuid() } == 0, "run as root")?;
    let valid = matches!(args,[a,p,n] if a=="resume" && p=="prod" && name(n))
        || matches!(args,[a,p,n,img] if a=="create" && p=="prod" && name(n) && image_alias(img))
        || matches!(args,[a,p,n,img,flag] if a=="create" && p=="prod" && name(n) && image_alias(img) && flag=="--plan");
    if !valid {
        return Ok((
            2,
            json!({"schema":1,"phase":"usage","reason_code":"invalid_arguments","retryable":false,"next":"deploy-guest --help"}),
        ));
    }
    let service = &args[2];
    require(
        Path::new("/etc/backup-guests-instances.json").try_exists()?,
        "per-instance deployment required",
    )?;
    if args.len() == 5 {
        let config = config()?;
        let image = resolve_image("prod", &args[3])?;
        let (spec, kind, revision) = preflight_create(&config, "prod", service, &image)?;
        let policy = spec
            .backup
            .clone()
            .unwrap_or_else(backup_guests::policy::Policy::legacy);
        return Ok((
            0,
            json!({"schema":1,"phase":"plan","operation_id":null,"reason_code":"preview",
            "retryable":true,"name":service,"kind":kind,"image":image,"revision":revision,
            "type":spec.instance_type,"volumes":spec.volumes,"unbacked_data":spec.unbacked_data,"root_size":spec.root_size,"memory":spec.memory,
            "cpu":spec.cpu,"policy":policy,"next":format!("deploy-guest create prod {service} {image}")}),
        ));
    }
    let result = Command::new(std::env::current_exe()?)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()?;
    let state = json_output(cmd("backup-guests").args(["deployment-status", service]))?;
    let mut row = state["services"][0].clone();
    if row.is_null() {
        return Err("no deployment record created".into());
    }
    let mut code = result.code().unwrap_or(1);
    if row["phase"] == "blocked" {
        code = 4;
    }
    if code == 3 && row["phase"] == "protected" {
        row["phase"] = json!("guest_setup");
        row["reason"] = json!("backup verified, guest credentials unconfirmed");
        row["next"] = json!(format!(
            "check deploy status {service} --details and use deploy setup {service} if needed"
        ));
    }
    row["schema"] = json!(1);
    row["reason_code"] = if code == 1 {
        json!("command_failed")
    } else {
        row["phase"].clone()
    };
    Ok((code, row))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!("{HELP}");
        return;
    }
    if args.last().is_some_and(|v| v == "--json")
        && args
            .first()
            .is_some_and(|v| matches!(v.as_str(), "create" | "resume"))
    {
        let (code,result)=machine(&args[..args.len()-1]).unwrap_or_else(|e|{
            eprintln!("deploy-guest: {e}");
            (1,json!({"schema":1,"phase":"error","operation_id":null,"reason_code":"command_failed","retryable":false,"next":"inspect deployment state"}))
        });
        println!("{result}");
        std::process::exit(code);
    }
    let result = match args.first().map(String::as_str) {
        Some("recover") => {
            Err("recovery moved to backup-guests restore PROJECT [NAME [POINT]]".into())
        }
        Some(
            "--apply-upgrade" | "health" | "sync" | "import" | "create" | "upgrade"
            | "upgrade-path" | "remove" | "resume" | "status" | "cancel" | "--locked",
        ) => run(args),
        _ => Err(HELP.into()),
    };
    if let Err(e) = result {
        eprintln!("deploy-guest: {e}");
        std::process::exit(if e.is::<PendingSetup>() { 3 } else { 1 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_confirmation_defaults_to_no_and_accepts_only_yes() {
        use std::io::Read;
        use std::os::fd::{AsRawFd, FromRawFd};
        if let Ok(marker) = std::env::var("SERVICE_DEPLOY_CONFIRM_TEST") {
            let action = std::env::var("SERVICE_DEPLOY_CONFIRM_ACTION").unwrap();
            if confirm_changes(
                "Storage changes; capacity available; DATA-LOSS WARNING\n",
                &action,
                false,
            )
            .is_ok()
            {
                fs::write(marker, "approved").unwrap();
            }
            return;
        }
        let work = Temp(std::env::temp_dir().join(format!(
            "confirmation-test-{}-{}",
            std::process::id(),
            stamp().unwrap()
        )));
        fs::create_dir(&work.0).unwrap();
        for action in ["upgrade", "restore"] {
            for answer in ["", "n", "no", "sure", "Y", "yes"] {
                let marker = work.0.join("approved");
                let (mut master, mut slave) = (-1, -1);
                assert_eq!(
                    unsafe {
                        libc::openpty(
                            &mut master,
                            &mut slave,
                            std::ptr::null_mut(),
                            std::ptr::null(),
                            std::ptr::null(),
                        )
                    },
                    0
                );
                let mut terminal = unsafe { File::from_raw_fd(master) };
                let slave = unsafe { File::from_raw_fd(slave) };
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "tests::terminal_confirmation_defaults_to_no_and_accepts_only_yes",
                        "--nocapture",
                    ])
                    .env("SERVICE_DEPLOY_CONFIRM_TEST", &marker)
                    .env("SERVICE_DEPLOY_CONFIRM_ACTION", action)
                    .stdin(slave.try_clone().unwrap())
                    .stdout(slave.try_clone().unwrap())
                    .stderr(slave)
                    .spawn()
                    .unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let mut output = String::new();
                while !output.contains("[y/N]") && std::time::Instant::now() < deadline {
                    let mut poll = libc::pollfd {
                        fd: terminal.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if unsafe { libc::poll(&mut poll, 1, 100) } > 0 {
                        let mut buffer = [0; 1024];
                        match terminal.read(&mut buffer) {
                            Ok(n) if n > 0 => {
                                output.push_str(&String::from_utf8_lossy(&buffer[..n]))
                            }
                            _ => break,
                        }
                    }
                }
                if !output.contains("[y/N]") {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("missing confirmation prompt: {output}");
                }
                assert!(
                    output.contains("capacity available") && output.contains("DATA-LOSS WARNING"),
                    "{output}"
                );
                assert!(output.contains(&format!("and {action}?")), "{output}");
                writeln!(terminal, "{answer}").unwrap();
                assert!(child.wait().unwrap().success());
                assert_eq!(
                    marker.exists(),
                    matches!(answer, "Y" | "yes"),
                    "answer {answer:?}"
                );
                if marker.exists() {
                    fs::remove_file(&marker).unwrap();
                }
            }
        }
    }

    #[test]
    fn image_aliases_are_local_and_allow_timestamp_names() {
        for alias in [
            "paperless-20261210T212231",
            "t3code-20261210T212231-901825349Z-af3c94c4",
            "release_1.0",
        ] {
            assert!(image_alias(alias), "{alias}");
        }
        for alias in [
            "",
            "remote:image",
            "../image",
            "/image",
            "a?project=prod",
            "a#b",
            "a b",
            "-image",
            "ä",
        ] {
            assert!(!image_alias(alias), "{alias}");
        }
        assert!(!image_alias(&"a".repeat(256)));
        // Full fingerprints remain usable without any alias lookup.
        let fingerprint = "a".repeat(64);
        assert_eq!(resolve_image("test", &fingerprint).unwrap(), fingerprint);
    }
    #[test]
    fn rejects_untrusted_artifact_paths_and_missing_checksums() {
        let good="metadata.tar.xz\nrootfs.tar.xz\nSHA256SUMS\nsource-revision.txt\nflake.lock\nrelease.txt\n";
        let files = archive_files(good).unwrap();
        for suffix in ["../root/.ssh/authorized_keys\n", "release.txt\n", "dir/\n"] {
            assert!(archive_files(&format!("{good}{suffix}")).is_err());
        }
        let sums = files
            .iter()
            .filter(|f| *f != "SHA256SUMS")
            .map(|f| format!("{}  {f}\n", "a".repeat(64)))
            .collect::<String>();
        assert!(checksums(&sums, &files).is_ok());
        assert!(checksums("", &files).is_err());
        assert!(checksums(&format!("{sums}{}  ../escape\n", "a".repeat(64)), &files).is_err());
        assert!(checksums(&format!("{sums}{sums}"), &files).is_err());
    }
    #[test]
    fn only_successful_main_builds_are_accepted() {
        let good = json!({"status":"completed","conclusion":"success","head_branch":"main","head_sha":"a".repeat(40),"path":".github/workflows/build-guest.yml","event":"workflow_dispatch"});
        assert!(run_revision(&good).is_err());
        let mut automatic = good.clone();
        automatic["event"] = json!("push");
        automatic["path"] = json!(".github/workflows/ci.yml");
        assert!(run_revision(&automatic).is_ok());
        automatic["event"] = json!("pull_request");
        assert!(run_revision(&automatic).is_err());
        for (key, value) in [
            ("head_branch", "feature"),
            ("event", "pull_request"),
            ("conclusion", "failure"),
            ("path", "other.yml"),
            ("head_sha", "main"),
        ] {
            let mut bad = good.clone();
            bad["path"] = json!(".github/workflows/ci.yml");
            bad["event"] = json!("push");
            bad[key] = json!(value);
            assert!(run_revision(&bad).is_err());
        }
    }
    #[test]
    fn detects_service_from_artifact_name_and_revision() {
        let revision = "a".repeat(40);
        assert_eq!(
            releases::release("home-assistant-1.4.1-aaaaaaaa-attested", &revision).unwrap(),
            ("home-assistant", "1.4.1")
        );
        for bad in [
            "t3code-1.2.3-aaaaaaaa",
            "bad name-1.2.3-aaaaaaaa-attested",
            "t3code-1.2.3-bbbbbbbb-attested",
            "t3code-0.01.0-aaaaaaaa-attested",
            "t3code-1.2-aaaaaaaa-attested",
        ] {
            assert!(releases::release(bad, &revision).is_err());
        }
    }

    #[test]
    fn enrollment_diagnostics_never_relay_guest_output() {
        for (code, out, err, expected) in [
            (1, "provider: not enrolled", "", "not enrolled"),
            (1, "provider: identity is offline", "", "offline"),
            (
                1,
                "ready",
                "systemctl is-active --quiet private",
                "not active",
            ),
            (124, "", "", "timed out"),
            (1, "BACKUP/1 fake", "secret", "check failed"),
        ] {
            let reason = enrollment_failure(Some(code), out.as_bytes(), err.as_bytes());
            assert!(reason.contains(expected));
            assert!(
                !reason.contains("secret")
                    && !reason.contains("BACKUP/1")
                    && !reason.contains("private")
            );
        }
    }
}
