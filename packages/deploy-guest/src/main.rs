mod remove;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use backup_guests::{lifecycle::*, local::BackupSource};
fn utc_timestamp() -> Result<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let seconds: libc::time_t = now.as_secs().try_into()?;
    let mut value = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::gmtime_r(&seconds, value.as_mut_ptr()) }.is_null() {
        return Err("cannot format image creation time as UTC".into());
    }
    let value = unsafe { value.assume_init() };
    Ok(format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}",
        value.tm_year + 1900,
        value.tm_mon + 1,
        value.tm_mday,
        value.tm_hour,
        value.tm_min,
        value.tm_sec
    ))
}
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
fn gh(config: &Config, endpoint: &str) -> Result<Command> {
    let mut c = as_user(config, "gh")?;
    c.args([
        "api",
        "--hostname",
        "github.com",
        &format!("repos/{}/{endpoint}", config.repository),
    ]);
    Ok(c)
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
            && run["path"] == ".github/workflows/build-guest.yml"
            && run["event"] == "workflow_dispatch",
        "run must be a successful Build guest dispatch from main",
    )?;
    let rev = run["head_sha"]
        .as_str()
        .ok_or("run has no source revision")?;
    require(hex(rev, &[40, 64]), "invalid source revision")?;
    Ok(rev)
}
fn artifact_kind<'a>(artifact_name: &'a str, revision: &str) -> Result<&'a str> {
    let suffix = format!("-{revision}");
    let kind = artifact_name
        .strip_suffix(&suffix)
        .ok_or("artifact name does not match the workflow revision")?;
    require(name(kind), "artifact has an invalid service name")?;
    Ok(kind)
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
#[derive(Deserialize, Serialize)]
struct PreparedImport {
    directory: PathBuf,
    kind: String,
    revision: String,
    metadata: String,
}

fn prepare_import(config: &Config, run: &str, temp: &Temp) -> Result<PreparedImport> {
    require(
        !run.is_empty() && run.bytes().all(|b| b.is_ascii_digit()),
        "invalid GitHub Actions run ID",
    )?;
    progress(&format!("checking GitHub Actions run {run}"));
    let info = json_output(&mut gh(config, &format!("actions/runs/{run}"))?)?;
    let revision = run_revision(&info)?;
    progress("locating the run's unexpired service artifact");
    let artifacts = json_output(&mut gh(
        config,
        &format!("actions/runs/{run}/artifacts?per_page=100"),
    )?)?;
    let items = artifacts["artifacts"]
        .as_array()
        .ok_or("missing artifacts")?;
    require(
        artifacts["total_count"].as_u64() == Some(items.len() as u64),
        "artifact pagination is unsupported",
    )?;
    let matches: Vec<_> = items
        .iter()
        .filter(|a| {
            a["expired"] == false
                && a["name"]
                    .as_str()
                    .is_some_and(|artifact_name| artifact_kind(artifact_name, revision).is_ok())
        })
        .collect();
    require(
        matches.len() == 1,
        "expected exactly one unexpired service artifact",
    )?;
    let artifact = matches[0];
    let kind = artifact_kind(
        artifact["name"].as_str().ok_or("artifact has no name")?,
        revision,
    )?
    .to_owned();
    progress(&format!(
        "run succeeded for {kind} at {revision}; validating its service definition"
    ));
    progress("fetching the exact source commit for provenance checks");
    execute(as_user(config, "git")?.args([
        "-C",
        config.checkout.to_str().ok_or("non-UTF-8 checkout")?,
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "origin",
        revision,
    ]))?;
    spec(config, &kind, revision)?; // Exact Git definition must already be available locally.
    let id = artifact["id"].as_u64().ok_or("invalid artifact ID")?;
    let digest = artifact["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .ok_or("GitHub artifact digest is missing")?;
    require(hex(digest, &[64]), "invalid GitHub artifact digest")?;
    let zip = temp.0.join("artifact.zip");
    timed(&format!("downloading artifact {id}"), || {
        execute(gh(config, &format!("actions/artifacts/{id}/zip"))?.stdout(File::create(&zip)?))
    })?;
    let verification = Instant::now();
    progress(&format!("verifying artifact digest sha256:{digest}"));
    require(
        sha256(&zip)? == digest,
        "download differs from GitHub artifact digest",
    )?;
    let files = archive_files(&String::from_utf8(output(
        cmd("unzip").arg("-Z1").arg(&zip),
    )?)?)?;
    progress("checking release file checksums and source provenance");
    for file in &files {
        // Extract individually to pre-opened files: never trust ZIP paths/symlinks/modes.
        execute(
            cmd("unzip")
                .arg("-p")
                .arg(&zip)
                .arg(file)
                .stdout(File::create(temp.0.join(file))?),
        )?;
    }
    for (file, hash) in checksums(&fs::read_to_string(temp.0.join("SHA256SUMS"))?, &files)? {
        require(
            sha256(&temp.0.join(file))? == hash,
            "release checksum mismatch",
        )?;
    }
    require(
        fs::read_to_string(temp.0.join("source-revision.txt"))?.trim() == revision,
        "artifact revision differs from workflow revision",
    )?;
    let release = fields(&fs::read_to_string(temp.0.join("release.txt"))?)?;
    let metadata = release.get("metadata").ok_or("missing metadata name")?;
    require(
        release.len() == 4
            && release.get("guest").map(String::as_str) == Some(kind.as_str())
            && release.get("project").map(String::as_str) == Some("runtime")
            && release.get("payload").map(String::as_str) == Some("rootfs.tar.xz")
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
    fs::remove_file(zip)?;
    progress(&format!(
        "verified artifact in {:.1}s",
        verification.elapsed().as_secs_f64()
    ));
    Ok(PreparedImport {
        directory: temp.0.clone(),
        kind,
        revision: revision.into(),
        metadata: metadata.clone(),
    })
}

fn publish_import(config: &Config, project: &str, prepared: PreparedImport) -> Result<()> {
    let PreparedImport {
        directory,
        kind,
        revision,
        metadata,
    } = prepared;
    let base = format!("{kind}-{}", utc_timestamp()?);
    let aliases = query(project, "images/aliases?recursion=1")?;
    let aliases = aliases.as_array().ok_or("invalid image alias list")?;
    let alias_exists = |alias: &str| aliases.iter().any(|entry| entry["name"] == alias);
    let alias = if alias_exists(&base) {
        format!("{base}-{}", stamp()?)
    } else {
        base
    };
    require(
        !alias_exists(&alias),
        "image alias already exists; retry import later",
    )?;
    timed(
        &format!("importing verified {kind} image into Incus project {project}"),
        || {
            execute(
                incus(project)
                    .args(["image", "import"])
                    .arg(directory.join(metadata))
                    .arg(directory.join("rootfs.tar.xz"))
                    .args(["--alias", &alias]),
            )
        },
    )?;
    let imported = query(project, &format!("images/aliases/{alias}"))?;
    let fingerprint = imported["target"]
        .as_str()
        .ok_or("image alias has no fingerprint")?;
    require(hex(fingerprint, &[64]), "invalid imported fingerprint")?;
    let image = query(project, &format!("images/{fingerprint}"))?;
    require(
        image["type"] == "container"
            && image["cached"] == false
            && image["auto_update"] == false
            && image["expires_at"] == "0001-01-01T00:00:00Z",
        "image must be a retained, non-updating container image",
    )?;
    for (key, value) in [
        ("kind", kind.as_str()),
        ("revision", revision.as_str()),
        ("repository", config.repository.as_str()),
    ] {
        if let Some(old) = image["properties"][format!("user.service.{key}")].as_str() {
            require(old == value, "existing image has conflicting provenance")?;
        }
    }
    let description = format!("incus-lab {kind} service ({})", &revision[..8]);
    execute(incus(project).args([
        "image",
        "set-property",
        fingerprint,
        &format!("description={description}"),
        &format!("user.service.kind={kind}"),
        &format!("user.service.revision={revision}"),
        &format!("user.service.repository={}", config.repository),
    ]))?;
    progress(&format!("retaining image alias {alias}"));
    progress(&format!(
        "import complete: {kind} revision {revision}; image alias {alias}; fingerprint {fingerprint}"
    ));
    // The operator-facing reference is also directly accepted by create/rotate.
    println!("{alias}");
    Ok(())
}
fn create(config: &Config, project: &str, name: &str, fingerprint: &str) -> Result<()> {
    let (spec, kind, revision) = timed(
        &format!("reading local image definition for {project}/{name}"),
        || image_spec(config, project, fingerprint),
    )?;
    progress(&format!(
        "creating {project}/{name} from {kind} revision {revision}"
    ));
    pool(project)?;
    storage::pools(project, &spec.volumes)?;
    storage::check_create(project, &spec.volumes, &spec.root_size)?;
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
            execute(incus(project).args([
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
                "security.privileged=false",
                "-c",
                &format!("security.nesting={}", spec.nesting),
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
            ]))
        },
    )?;
    spec.attach_render_device(project, name)?;
    for (role, volume) in &spec.volumes {
        execute(incus(project).args([
            "config",
            "device",
            "add",
            name,
            role,
            "disk",
            &format!("pool={}", volume.pool),
            &format!("source={name}-{role}"),
            &format!("path=/{role}"),
        ]))?;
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
fn run(mut args: Vec<String>) -> Result<()> {
    require(
        unsafe { libc::geteuid() } == 0,
        "run deploy-guest as root on the Incus host",
    )?;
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
    let prepared = if locked && args.first().is_some_and(|s| s == "--prepared-import") {
        require(args.len() >= 2, "missing staged import")?;
        args.remove(0);
        Some(serde_json::from_str(&args.remove(0))?)
    } else {
        None
    };
    let yes_option = args
        .last()
        .filter(|s| matches!(s.as_str(), "--yes-resources" | "--yes-data-loss"))
        .cloned();
    if let Some(option) = &yes_option {
        require(
            !locked
                && args.first().is_some_and(|action| {
                    (action == "rotate" && option == "--yes-resources")
                        || (action == "remove" && option == "--yes-data-loss")
                }),
            "invalid confirmation option",
        )?;
        args.pop();
    }
    require(args.len() >= 3, "usage: deploy-guest remove PROJECT NAME [--yes-data-loss] | import PROJECT RUN_ID | create PROJECT NAME IMAGE | rotate PROJECT NAME IMAGE [--yes-resources]")?;
    let action = &args[0];
    let project = &args[1];
    require(
        matches!(project.as_str(), "prod" | "test"),
        "project must be prod or test",
    )?;
    require(
        matches!(action.as_str(), "import" | "create" | "rotate" | "remove")
            && args.len()
                == if action == "import" || action == "remove" {
                    3
                } else {
                    4
                },
        "invalid command arguments",
    )?;
    if action == "import" {
        require(
            !args[2].is_empty() && args[2].bytes().all(|b| b.is_ascii_digit()),
            "RUN_ID must be the numeric ID from the GitHub Actions URL",
        )?;
    } else {
        require(name(&args[2]), "invalid instance name")?;
    }
    if !locked && matches!(action.as_str(), "create" | "rotate") {
        args[3] = resolve_image(project, &args[3])?;
    }
    let action = &args[0];
    let project = &args[1];
    let config = config()?;
    if !locked {
        let mut lock = cmd("backup-guests");
        lock.arg("with-lock");
        if matches!(action.as_str(), "import" | "create" | "rotate") {
            lock.arg("--wait");
        }
        // Keep verified files private and alive until the synchronous worker exits.
        let import_temp = (action == "import").then(Temp::new).transpose()?;
        let prepared = import_temp
            .as_ref()
            .map(|temp| prepare_import(&config, &args[2], temp))
            .transpose()?;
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
        if action == "rotate" {
            let (source, token) = prepare_root_change(
                &config,
                project,
                &args[2],
                action,
                &args[3],
                yes_option.is_some(),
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
        if let Some(prepared) = prepared {
            lock.arg("--prepared-import")
                .arg(serde_json::to_string(&prepared)?);
        }
        return execute(lock.args(args));
    }
    require_supervisor()?;
    match action.as_str() {
        "import" => publish_import(&config, project, prepared.ok_or("missing staged import")?),
        "create" => create(&config, project, &args[2], &args[3]),
        "remove" => remove::apply(
            &config,
            project,
            &args[2],
            approval.as_deref(),
            backup_source.as_ref(),
        ),
        "rotate" => apply_operation(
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

  import PROJECT RUN_ID
  create PROJECT NAME IMAGE
  rotate PROJECT NAME IMAGE [--yes-resources]
  remove PROJECT NAME [--yes-data-loss]

Remove retires the service and preserves off-host history.
Use backup-guests restore PROJECT [NAME [POINT]] to recover a service.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!("{HELP}");
        return;
    }
    let result = match args.first().map(String::as_str) {
        Some("recover") => {
            Err("recovery moved to backup-guests restore PROJECT [NAME [POINT]]".into())
        }
        Some("import" | "create" | "rotate" | "remove" | "--locked") => run(args),
        _ => Err(HELP.into()),
    };
    if let Err(e) = result {
        eprintln!("deploy-guest: {e}");
        std::process::exit(1);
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
        for action in ["rotate", "restore"] {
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
        assert!(run_revision(&good).is_ok());
        for (key, value) in [
            ("head_branch", "feature"),
            ("event", "pull_request"),
            ("conclusion", "failure"),
            ("path", "other.yml"),
            ("head_sha", "main"),
        ] {
            let mut bad = good.clone();
            bad[key] = json!(value);
            assert!(run_revision(&bad).is_err());
        }
    }
    #[test]
    fn detects_service_from_artifact_name_and_revision() {
        let revision = "a".repeat(40);
        assert_eq!(
            artifact_kind(&format!("t3code-{revision}"), &revision).unwrap(),
            "t3code"
        );
        assert_eq!(
            artifact_kind(&format!("reference-container-{revision}"), &revision).unwrap(),
            "reference-container"
        );
        assert!(artifact_kind(&format!("t3code-{revision}"), &"b".repeat(40)).is_err());
        assert!(artifact_kind(&format!("bad name-{revision}"), &revision).is_err());
    }
}
