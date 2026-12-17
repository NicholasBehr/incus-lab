use crate::journal::{Journal, JournalStore, Phase};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManifestVolume {
    pub pool: String,
    pub source: String,
    pub mount: String,
    pub dataset: String,
    pub snapshot: String,
    pub snapshot_guid: String,
    pub archive_path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecoveryMetadata {
    /// Unix seconds are UTC; use the first snapshot's ZFS creation time.
    pub capture_timestamp_unix: u64,
    pub configuration_revision: Option<String>,
    pub root_image: String,
    pub image_archive: String,
    pub image_properties: BTreeMap<String, String>,
    pub ownership_mapping: BTreeMap<String, String>,
    pub persistence_devices: BTreeMap<String, BTreeMap<String, String>>,
    pub external_dependencies: BTreeMap<String, BTreeMap<String, String>>,
    pub volume_properties: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub host: String,
    pub project: String,
    pub instance: String,
    pub instance_type: String,
    pub recovery_point: String,
    pub original_status: String,
    pub consistency: String,
    pub root_included: bool,
    pub volumes: Vec<ManifestVolume>,
    pub recovery_metadata: RecoveryMetadata,
}

impl Manifest {
    pub fn validate(&self, journal: &Journal, host: &str) -> Result<(), String> {
        if self.schema_version != 2
            || self.host != host
            || self.project != journal.project
            || self.instance != journal.instance
            || self.instance_type != journal.instance_kind
            || self.recovery_point != journal.recovery_point
            || self.original_status != journal.original_status
            || self.consistency != "clean-shutdown"
            || self.root_included
            || self.volumes.len() != journal.snapshots.len()
        {
            return Err("archive manifest does not match recovery point".into());
        }
        if self.recovery_metadata.image_archive
            != crate::recovery::image_archive(&self.recovery_metadata.root_image)?
        {
            return Err("image archive reference mismatch".into());
        }
        let mut seen = BTreeSet::new();
        for volume in &self.volumes {
            let expected = journal
                .snapshots
                .iter()
                .find(|item| item.volume == volume.source && item.pool == volume.pool)
                .ok_or("manifest contains a volume outside recovery point")?;
            let (mount, path) = if volume.source == format!("{}-persist", journal.instance) {
                ("/persist", "volumes/persist")
            } else {
                ("/persist-data", "volumes/persist-data")
            };
            if volume.mount != mount
                || volume.archive_path != path
                || volume.snapshot != expected.snapshot
                || volume.dataset.is_empty()
                || volume.snapshot_guid.is_empty()
                || !seen.insert(&volume.source)
            {
                return Err("invalid manifest volume mapping".into());
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub(crate) struct RepositoryList {
    archives: Vec<ArchiveEntry>,
    encryption: Encryption,
    repository: RepositoryIdentity,
}

#[derive(Deserialize)]
pub(crate) struct ArchiveEntry {
    name: String,
    id: String,
}

#[derive(Deserialize)]
struct RepositoryIdentity {
    id: String,
}

#[derive(Deserialize)]
struct Encryption {
    mode: String,
}

#[derive(Deserialize)]
pub(crate) struct Item {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub source: Option<String>,
}

impl RepositoryList {
    pub(crate) fn validate(mut self) -> Result<(String, BTreeMap<String, String>), String> {
        let mut archives = BTreeMap::new();
        Self::extend(&mut archives, std::mem::take(&mut self.archives))?;
        Ok((self.validate_header()?, archives))
    }

    pub(crate) fn validate_header(self) -> Result<String, String> {
        if !self.archives.is_empty() {
            return Err("unexpected archives in inventory header".into());
        }
        if !self.encryption.mode.starts_with("repokey")
            && !self.encryption.mode.starts_with("keyfile")
        {
            return Err("unencrypted Borg repository rejected".into());
        }
        if !crate::recovery::fingerprint(&self.repository.id) {
            return Err("invalid Borg repository ID".into());
        }
        Ok(self.repository.id)
    }

    pub(crate) fn extend(
        archives: &mut BTreeMap<String, String>,
        entries: Vec<ArchiveEntry>,
    ) -> Result<(), String> {
        for entry in entries {
            if !crate::recovery::fingerprint(&entry.id)
                || archives.insert(entry.name, entry.id).is_some()
            {
                return Err("invalid or duplicate Borg archive identity".into());
            }
        }
        Ok(())
    }
}

pub struct BorgClient {
    pub(crate) repository: String,
    pub(crate) environment: BTreeMap<String, String>,
    pub(crate) worker: Option<crate::worker::Worker>,
    pub(crate) ssh_directory: Option<crate::recovery::PrivateDirectory>,
}

#[derive(PartialEq, Eq)]
pub struct Retention {
    // Approval covers the entire authenticated inventory, including checkpoints.
    inventory: (String, BTreeMap<String, String>),
    namespace: String,
    pub reports: Vec<String>,
    pub retained: Vec<Manifest>,
}

// Borg 1's prune list is carried in JSON log messages. Validate a decision for
// every authenticated archive and fail closed on unknown or incomplete output.
fn retained_from_log(log: &[u8], expected: &BTreeSet<String>) -> Result<BTreeSet<String>, String> {
    let mut decisions = BTreeMap::new();
    for line in log.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let entry: serde_json::Value =
            serde_json::from_slice(line).map_err(|e| format!("Borg retention log: {e}"))?;
        if entry["name"] != "borg.output.list" {
            continue;
        }
        let message = entry["message"]
            .as_str()
            .ok_or("missing Borg prune message")?;
        let (decision, rest) = message
            .rsplit_once(": ")
            .ok_or("invalid Borg prune decision")?;
        let archive = rest
            .split_whitespace()
            .next()
            .ok_or("missing Borg prune archive")?;
        let checkpoint = archive.strip_suffix(".checkpoint").or_else(|| {
            archive.rsplit_once(".checkpoint.").and_then(|(base, n)| {
                (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(base)
            })
        });
        if let Some(base) = checkpoint {
            let valid = safe_name(base)
                && expected.iter().any(|name| {
                    name.rsplit_once("--backup-guests-")
                        .is_some_and(|(series, _)| {
                            base.starts_with(&format!("{series}--backup-guests-"))
                        })
                });
            if !valid
                || !(decision == "Keeping checkpoint archive"
                    || decision == "Would prune"
                    || decision.starts_with("Pruning archive ("))
            {
                return Err(format!("invalid Borg checkpoint decision: {message}"));
            }
            // Checkpoints are incomplete uploads, never service recovery points.
            continue;
        }
        let kept = if decision.starts_with("Keeping archive (rule: ") {
            true
        } else if decision == "Would prune" || decision.starts_with("Pruning archive (") {
            false
        } else {
            return Err(format!("unknown Borg retention decision: {message}"));
        };
        if !expected.contains(archive) || decisions.insert(archive.to_owned(), kept).is_some() {
            return Err("Borg retention decision outside selected series or repeated".into());
        }
    }
    if decisions.keys().ne(expected.iter()) {
        return Err("incomplete Borg retention decisions".into());
    }
    Ok(decisions
        .into_iter()
        .filter_map(|(name, keep)| keep.then_some(name))
        .collect())
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn plain_directory(path: &Path) -> Result<(), String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|e| format!("inspect {}: {e}", path.display()))?;
    if !metadata.file_type().is_dir() {
        return Err(format!(
            "{} must be a directory, not a symlink",
            path.display()
        ));
    }
    Ok(())
}

fn plain_file(path: &Path) -> Result<(), String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|e| format!("inspect {}: {e}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!("{} must be a regular file", path.display()));
    }
    Ok(())
}

impl BorgClient {
    pub fn new(repository: &str) -> Result<Self, String> {
        if repository.is_empty() || repository.contains("::") {
            return Err("invalid Borg repository identity".into());
        }
        Ok(Self {
            repository: repository.into(),
            environment: BTreeMap::new(),
            worker: None,
            ssh_directory: None,
        })
    }

    /// Multiplex only the configured OpenSSH transport, scoped to this client.
    /// Never share a socket with a different credential or a later invocation.
    pub fn reuse_ssh(mut self) -> Result<Self, String> {
        if let Ok(ssh) = std::env::var("BORG_RSH") {
            if option_env!("BORG_WORKER").is_some()
                && self.repository.starts_with("ssh://")
                && ssh
                    .split_whitespace()
                    .next()
                    .is_some_and(|exe| exe == "ssh" || exe.ends_with("/ssh"))
                && !ssh.to_ascii_lowercase().contains("control")
            {
                let dir = crate::recovery::PrivateDirectory::new("bg")?;
                self.environment.insert(
                    "BORG_RSH".into(),
                    format!(
                        "{ssh} -o ControlMaster=auto -o ControlPersist=10 -o ControlPath={}/%C",
                        dir.0.display()
                    ),
                );
                self.ssh_directory = Some(dir);
                self.start_worker()?;
            }
        }
        Ok(self)
    }

    /// Synthetic tests can supply an isolated Borg base directory and passphrase.
    /// Production credentials should instead come from the systemd environment.
    pub fn with_environment(mut self, name: &str, value: &str) -> Self {
        if self.worker.take().is_some() {
            self.environment.remove("BORG_RSH");
            self.ssh_directory = None;
        }
        self.environment.insert(name.into(), value.into());
        self
    }

    pub(crate) fn run(
        &self,
        arguments: &[&str],
        directory: Option<&Path>,
    ) -> Result<Vec<u8>, String> {
        let result = self.run_output(arguments, directory)?;
        if arguments.first() == Some(&"prune") {
            eprint!("{}", String::from_utf8_lossy(&result.stderr));
        }
        Ok(result.stdout)
    }

    fn run_output(
        &self,
        arguments: &[&str],
        directory: Option<&Path>,
    ) -> Result<std::process::Output, String> {
        let program =
            if arguments.first() == Some(&"create") && arguments.contains(&"manifest.json") {
                option_env!("BORG_CREATE_HELPER").unwrap_or("borg")
            } else if matches!(arguments, ["check", "--verify-data", _])
                || (arguments.first() == Some(&"prune") && arguments.contains(&"--dry-run"))
            {
                option_env!("BORG_READ_HELPER").unwrap_or("borg")
            } else {
                "borg"
            };
        let mut command = self.command(program);
        command.args(arguments);
        if let Some(directory) = directory {
            command.current_dir(directory);
        }
        let result = command
            .output()
            .map_err(|e| format!("cannot execute Borg: {e}"))?;
        if !result.status.success() {
            return Err(format!(
                "Borg {} failed: {}",
                arguments.first().copied().unwrap_or(""),
                String::from_utf8_lossy(&result.stderr).trim()
            ));
        }
        Ok(result)
    }

    pub(crate) fn repository_archives(&self) -> Result<Vec<String>, String> {
        Ok(self.repository_inventory(false)?.1.into_keys().collect())
    }

    pub fn repository_inventory(
        &self,
        checkpoints: bool,
    ) -> Result<(String, BTreeMap<String, String>), String> {
        self.with_reader(checkpoints, |reader| {
            Ok((reader.id.clone(), std::mem::take(&mut reader.archives)))
        })
    }

    pub(crate) fn cli_inventory(
        &self,
        checkpoints: bool,
    ) -> Result<(String, BTreeMap<String, String>), String> {
        let version =
            String::from_utf8(self.run(&["--version"], None)?).map_err(|e| e.to_string())?;
        if !version.starts_with("borg 1.") {
            return Err("Borg 1.x is required by this archive adapter".into());
        }
        let mut args = vec!["list", "--json"];
        if checkpoints {
            args.push("--consider-checkpoints");
        }
        args.push(&self.repository);
        let listed: RepositoryList = serde_json::from_slice(&self.run(&args, None)?)
            .map_err(|e| format!("parse Borg repository listing: {e}"))?;
        listed.validate()
    }

    /// Check reachability and encryption before a service is stopped.
    pub fn preflight(&self) -> Result<(), String> {
        self.repository_archives().map(|_| ())
    }

    /// Read every encrypted archive and data chunk without repairing or pruning.
    pub fn verify_data(&self) -> Result<(), String> {
        if option_env!("BORG_READ_HELPER").is_none() {
            self.preflight()?;
        }
        self.run(&["check", "--verify-data", &self.repository], None)?;
        Ok(())
    }

    /// Discover historical service series from authenticated repository metadata.
    /// Validate every selected archive before any destructive command is issued.
    pub fn prune(
        &self,
        host: &str,
        only: Option<&str>,
        dry_run: bool,
    ) -> Result<Retention, String> {
        self.retention(host, only, dry_run, None)
    }

    pub fn apply_retention(
        &self,
        host: &str,
        only: Option<&str>,
        approved: &Retention,
    ) -> Result<Retention, String> {
        self.retention(host, only, false, Some(approved))
    }

    fn retention(
        &self,
        host: &str,
        only: Option<&str>,
        dry_run: bool,
        approved: Option<&Retention>,
    ) -> Result<Retention, String> {
        if !safe_name(host) || only.is_some_and(|name| !safe_name(name)) {
            return Err("unsafe retention host/service".into());
        }
        let namespace = match only {
            Some(name) => format!("{host}--prod--{name}--"),
            None => format!("{host}--prod--"),
        };
        let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut manifests = BTreeMap::new();
        let (inventory, archives) = self.with_reader(true, |reader| {
            // Match Borg 1's default list filter, retaining checkpoints in the
            // approval identity but never treating them as complete captures.
            let archives = reader
                .archives
                .keys()
                .filter(|name| !name.contains(".checkpoint"))
                .cloned()
                .collect::<Vec<_>>();
            let selected: Vec<_> = archives
                .iter()
                .filter(|name| name.starts_with(&namespace))
                .cloned()
                .collect();
            for chunk in selected.chunks(crate::reader::MANIFEST_BATCH) {
                for (archive, manifest) in chunk.iter().zip(
                    reader
                        .manifests(chunk)
                        .map_err(|e| format!("invalid retention manifest: {e}"))?,
                ) {
                    if only.is_some_and(|name| manifest.instance != name) {
                        continue;
                    }
                    let prefix = format!("{host}--prod--{}--backup-guests-", manifest.instance);
                    groups.entry(prefix).or_default().insert(archive.clone());
                    manifests.insert(archive.clone(), manifest);
                }
            }
            Ok((
                (reader.id.clone(), std::mem::take(&mut reader.archives)),
                archives,
            ))
        })?;
        if approved.is_some_and(|plan| plan.inventory != inventory || plan.namespace != namespace) {
            return Err("Borg repository changed after approval; retry".into());
        }
        for (prefix, expected) in &groups {
            // Inventory keys are sorted. Search just the contiguous series,
            // still rejecting overlapping prefixes and extra archives.
            let start = archives.partition_point(|name| name < prefix);
            let selected = archives[start..]
                .iter()
                .take_while(|name| name.starts_with(prefix));
            if selected.ne(expected.iter()) {
                return Err(format!("ambiguous retention series: {prefix}"));
            }
        }
        if !dry_run {
            self.verify_data()?;
        }
        let mut reports = Vec::new();
        let mut retained = BTreeSet::new();
        let guarded = !dry_run && option_env!("BORG_REMOVE_HELPER").is_some();
        let all;
        let batches: Vec<_> = if (guarded || (dry_run && option_env!("BORG_READ_HELPER").is_some()))
            && groups.len() > 1
        {
            // Commas cannot occur in a validated service or host name.
            let patterns = groups
                .keys()
                .map(|prefix| format!("{prefix}*"))
                .collect::<Vec<_>>()
                .join(",");
            all = manifests.keys().cloned().collect();
            vec![(patterns, &all)]
        } else {
            groups
                .iter()
                .map(|(prefix, expected)| (format!("{prefix}*"), expected))
                .collect()
        };
        for (pattern, expected) in batches {
            let mut args = vec![
                "prune",
                "--list",
                "--log-json",
                "--keep-daily=7",
                "--keep-weekly=4",
                "--keep-monthly=12",
                "--keep-yearly=3",
                "--glob-archives",
                &pattern,
            ];
            if dry_run {
                args.push("--dry-run");
            }
            args.push(&self.repository);
            let log = if guarded {
                self.guarded_mutation(&args, &inventory)?
            } else {
                self.run_output(&args, None)?.stderr
            };
            retained.extend(retained_from_log(&log, expected)?);
            for line in log.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
                let entry: serde_json::Value =
                    serde_json::from_slice(line).map_err(|e| e.to_string())?;
                if let Some(message) = entry["message"].as_str() {
                    eprintln!("{message}");
                }
            }
        }
        for prefix in groups.keys() {
            reports.push(format!(
                "{} {prefix}",
                if dry_run {
                    "planned retention"
                } else {
                    "pruned"
                }
            ));
        }
        if !dry_run {
            // Real cleanup always uses the committed repository state, never a
            // prediction or log alone. Prune errors cannot reach local deletion.
            let actual = self
                .repository_archives()?
                .into_iter()
                .filter(|name| groups.keys().any(|prefix| name.starts_with(prefix)))
                .collect::<BTreeSet<_>>();
            if actual != retained {
                return Err(
                    "Borg retention changed while pruning; local snapshots preserved".into(),
                );
            }
        }
        Ok(Retention {
            inventory,
            namespace,
            reports,
            retained: retained
                .into_iter()
                .map(|name| {
                    manifests
                        .remove(&name)
                        .expect("validated retention decision")
                })
                .collect(),
        })
    }

    pub fn compact(&self) -> Result<(), String> {
        self.verify_data()?;
        self.run(&["compact", &self.repository], None)?;
        Ok(())
    }

    pub fn committed_manifest(&self, journal: &Journal, host: &str) -> Result<Manifest, String> {
        journal.validate()?;
        if journal.phase != Phase::Archived || !safe_name(host) {
            return Err("cleanup requires an archived recovery point".into());
        }
        let name = format!(
            "{host}--{}--{}--{}",
            journal.project, journal.instance, journal.recovery_point
        );
        self.with_reader(false, |reader| {
            let inspection = crate::timed("verifying committed persistence archive", || {
                reader.inspect(&name, "manifest.json", false, true)
            })?;
            let manifest: Manifest = serde_json::from_str(&inspection.metadata)
                .map_err(|e| format!("read committed manifest: {e}"))?;
            manifest.validate(journal, host)?;
            crate::timed("verifying root image archive", || {
                reader.image(&manifest.recovery_metadata.root_image, true)
            })?;
            Ok(manifest)
        })
    }

    pub(crate) fn verify_archive(&self, archive: &str, manifest: &Manifest) -> Result<(), String> {
        self.with_reader(false, |reader| {
            reader.check_archive(archive, manifest, false)
        })
    }
}

impl crate::reader::Reader<'_> {
    pub(crate) fn check_archive(
        &mut self,
        archive: &str,
        manifest: &Manifest,
        verify: bool,
    ) -> Result<(), String> {
        let inspection = self.inspect(archive, "manifest.json", true, verify)?;
        Self::validate_inspection(inspection, manifest)
    }

    pub(crate) fn validate_inspection(
        inspection: crate::reader::Inspection,
        manifest: &Manifest,
    ) -> Result<(), String> {
        let mut paths = BTreeMap::new();
        for item in inspection.items {
            if item
                .path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
                || Path::new(&item.path)
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(format!("invalid archive path: {}", item.path));
            }
            if !item.path.starts_with("volumes/persist/")
                && item.path != "volumes/persist"
                && !item.path.starts_with("volumes/persist-data/")
                && item.path != "volumes/persist-data"
                && !item.path.starts_with("config/")
                && item.path != "config"
                && item.path != "manifest.json"
            {
                return Err(format!("unexpected archive path: {}", item.path));
            }
            if item.path.starts_with("config/")
                && (![
                    "config/instance.yaml",
                    "config/expanded.yaml",
                    "config/volumes.json",
                    "config/instance.json",
                ]
                .contains(&item.path.as_str())
                    || item.kind != "-"
                    || item.source.as_ref().is_some_and(|s| !s.is_empty()))
            {
                return Err("unsafe recovery configuration item".into());
            }
            if item.kind == "-" {
                if let Some(source) = item.source.as_ref().filter(|s| !s.is_empty()) {
                    let role = item.path.split('/').take(2).collect::<Vec<_>>().join("/");
                    if !source.starts_with(&format!("{role}/"))
                        || source
                            .split('/')
                            .any(|p| p.is_empty() || p == "." || p == "..")
                    {
                        return Err("hard link crosses archive boundary".into());
                    }
                }
            }
            if paths.insert(item.path, item.kind).is_some() {
                return Err("duplicate archive path".into());
            }
        }
        for path in paths.keys() {
            let mut parent = Path::new(path).parent();
            while let Some(value) = parent.filter(|v| !v.as_os_str().is_empty()) {
                let text = value.to_str().ok_or("invalid archive parent")?;
                // Borg omits the common `volumes` parent when selected roots are explicit.
                if text != "volumes" && paths.get(text).map(String::as_str) != Some("d") {
                    return Err(format!("archive parent is not a directory: {text}"));
                }
                parent = value.parent();
            }
        }
        for required in [
            "manifest.json",
            "config/instance.yaml",
            "config/expanded.yaml",
            "config/volumes.json",
            "config/instance.json",
            "volumes/persist",
        ] {
            if paths.get(required).map(String::as_str)
                != Some(if required == "volumes/persist" {
                    "d"
                } else {
                    "-"
                })
            {
                return Err(format!("archive missing {required}"));
            }
        }
        if manifest.volumes.len() == 2
            && paths.get("volumes/persist-data").map(String::as_str) != Some("d")
        {
            return Err("archive missing secondary volume".into());
        }
        if manifest.volumes.len() == 1
            && paths
                .keys()
                .any(|path| path.starts_with("volumes/persist-data"))
        {
            return Err("archive unexpectedly contains a secondary volume".into());
        }
        let archived_manifest: Manifest = serde_json::from_str(&inspection.metadata)
            .map_err(|e| format!("parse archived manifest: {e}"))?;
        if archived_manifest != *manifest {
            return Err("archived manifest differs from the recovery point".into());
        }
        Ok(())
    }
}

impl BorgClient {
    /// Verify a recovery point without extracting its contents to disk.
    /// Image verification is separate so shared image archives can be checked once.
    pub fn verify_recovery_point(
        &self,
        point: &crate::recovery::RecoveryPoint,
    ) -> Result<(), String> {
        crate::recovery::validate_manifest(&point.manifest, &point.archive)?;
        self.with_reader(false, |reader| {
            reader.check_archive(&point.archive, &point.manifest, true)
        })
    }

    /// A pre-existing archive is verified for idempotent crash recovery.
    /// The journal advances only after Borg has committed and verified it.
    pub fn archive_and_record(
        &self,
        store: &JournalStore,
        journal: &Journal,
        host: &str,
        stage: &Path,
    ) -> Result<(String, Manifest), String> {
        self.archive_in_run(store, journal, host, stage, &mut Default::default())
    }

    pub fn archive_in_run(
        &self,
        store: &JournalStore,
        journal: &Journal,
        host: &str,
        stage: &Path,
        verified: &mut crate::recovery::VerifiedImages,
    ) -> Result<(String, Manifest), String> {
        journal.validate()?;
        if !matches!(journal.phase, Phase::Snapshotted | Phase::Resumed) || !safe_name(host) {
            return Err("invalid journal phase or host for archive".into());
        }
        plain_directory(stage)?;
        if fs::metadata(stage)
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o077
            != 0
        {
            return Err("archive staging directory must be private".into());
        }
        plain_directory(&stage.join("config"))?;
        plain_directory(&stage.join("volumes"))?;
        plain_directory(&stage.join("volumes/persist"))?;
        if journal.snapshots.len() == 2 {
            plain_directory(&stage.join("volumes/persist-data"))?;
        }
        plain_file(&stage.join("manifest.json"))?;
        let manifest: Manifest = serde_json::from_slice(
            &fs::read(stage.join("manifest.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("parse staging manifest: {e}"))?;
        manifest.validate(journal, host)?;
        for file in [
            "config/instance.yaml",
            "config/expanded.yaml",
            "config/volumes.json",
            "config/instance.json",
        ] {
            plain_file(&stage.join(file))?;
        }
        let archive = format!(
            "{host}--{}--{}--{}",
            journal.project, journal.instance, journal.recovery_point
        );
        let (image, exists) =
            crate::timed("ensuring exact root image is retained off-host", || {
                self.prepare_image(
                    &journal.project,
                    &manifest.recovery_metadata.root_image,
                    &archive,
                    verified,
                )
            })?;
        if !exists {
            let target = format!("{}::{archive}", self.repository);
            let mut arguments = vec!["create"];
            if option_env!("BORG_CREATE_HELPER").is_some() {
                arguments.extend([
                    "--expect-image",
                    &image.repository,
                    &image.name,
                    &image.archive,
                ]);
            }
            arguments.extend([
                "--numeric-ids",
                "--compression",
                "zstd,3",
                &target,
                "manifest.json",
                "config",
                "volumes/persist",
            ]);
            if journal.snapshots.len() == 2 {
                arguments.push("volumes/persist-data");
            }
            crate::timed("uploading persistence archive", || {
                self.run(&arguments, Some(stage))
            })?;
        }
        crate::timed("verifying persistence archive", || {
            self.with_reader(false, |reader| {
                if reader.image_identity(&manifest.recovery_metadata.image_archive)? != image {
                    return Err("root image changed during backup".into());
                }
                reader.check_archive(&archive, &manifest, true)
            })
        })?;
        verified.0.insert(image.name.clone(), image);
        let mut archived = journal.clone();
        archived.phase = Phase::Archived;
        store.advance(&archived)?;
        Ok((archive, manifest))
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    #[test]
    fn native_prune_decisions_are_complete_and_bound_to_archive_names() {
        let log = |messages: &[&str]| {
            messages
                .iter()
                .map(|message| {
                    serde_json::json!({"name":"borg.output.list","message":message}).to_string()
                        + "\n"
                })
                .collect::<String>()
        };
        let expected = BTreeSet::from([
            "host--prod--app--backup-guests-1".into(),
            "host--prod--app--backup-guests-2".into(),
        ]);
        let keep = "Keeping archive (rule: daily #1):     host--prod--app--backup-guests-2 Fri, 2020-01-01 00:00:02 [id]";
        let prune = "Would prune:                         host--prod--app--backup-guests-1 Fri, 2020-01-01 00:00:01 [id]";
        assert_eq!(
            retained_from_log(log(&[keep, prune]).as_bytes(), &expected).unwrap(),
            BTreeSet::from(["host--prod--app--backup-guests-2".into()])
        );
        for messages in [
            vec![keep],
            vec![keep, keep],
            vec![keep, "Would prune: another-service"],
            vec![keep, "Unknown: host--prod--app--backup-guests-1"],
        ] {
            assert!(retained_from_log(log(&messages).as_bytes(), &expected).is_err());
        }
        assert!(retained_from_log(b"not-json", &expected).is_err());
    }
}
