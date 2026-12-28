use crate::journal::{Journal, JournalStore, Phase};
use crate::recovery::{ImageIdentity, ImageReceipt, VerifiedImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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

pub fn archived_version(properties: &BTreeMap<String, String>) -> Option<&str> {
    // Incus exposes image properties in the instance config under image.*.
    properties
        .get("image.user.service.version")
        .or_else(|| properties.get("user.service.version"))
        .map(String::as_str)
}

pub fn release_label(version: Option<&str>) -> &str {
    match version {
        Some(v) if crate::lifecycle::upgrade::version(v).is_ok() => v,
        Some(_) => "invalid",
        None => "legacy",
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Manifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<Box<crate::journal::BackupIdentity>>,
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
        if self.binding.as_deref() != journal.binding.as_ref()
            || self.binding.as_ref().is_some_and(|b| {
                self.recovery_metadata.configuration_revision.as_ref() != Some(&b.revision)
                    || self.recovery_metadata.root_image != b.image
            })
        {
            return Err("manifest deployment or repository identity changed".into());
        }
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
            } else if volume.source == format!("{}-data", journal.instance) {
                ("/data", "volumes/persist-data")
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

enum Verification {
    Full,
    Scheduled,
    FromArchive(String),
    AfterRotation(String),
}

impl Verification {
    fn accepts(&self, archive: &str) -> bool {
        match self {
            Self::Full => false,
            Self::Scheduled => true,
            Self::FromArchive(expected) | Self::AfterRotation(expected) => expected == archive,
        }
    }
    fn same_ownership(
        &self,
        old: &BTreeMap<String, String>,
        new: &BTreeMap<String, String>,
    ) -> bool {
        if old == new {
            return true;
        }
        // Rebuild can drop Incus' previous and queued mappings. Only the
        // current mapping describes the captured files. Require it explicitly
        // before ignoring these two bookkeeping keys on a pinned rotation.
        let relevant = |(key, _): &(&String, &String)| {
            !matches!(
                key.as_str(),
                "volatile.idmap.next" | "volatile.last_state.idmap"
            )
        };
        matches!(self, Self::AfterRotation(_))
            && old
                .get("volatile.idmap.current")
                .is_some_and(|v| !v.is_empty())
            && old.iter().filter(relevant).eq(new.iter().filter(relevant))
    }
    // Only rotation_source may pin a point across a root revision. It has
    // checked the journal, instance UUID, service, repository and volume set.
    fn same_source(
        &self,
        old: &crate::journal::BackupIdentity,
        new: &crate::journal::BackupIdentity,
    ) -> bool {
        old == new
            || (matches!(self, Self::AfterRotation(_))
                && old.service_id == new.service_id
                && old.repository_id == new.repository_id)
    }
}

pub struct BorgClient {
    pub(crate) expected_id: Option<String>,
    verification: Verification,
    reuse_image: bool,
    protected: Option<String>,
    retention: crate::policy::Retention,
    pub(crate) repository: String,
    pub(crate) environment: BTreeMap<String, String>,
    pub(crate) worker: Option<crate::worker::Worker>,
    pub(crate) repository_lock: Option<std::sync::Arc<std::fs::File>>,
    pub(crate) ssh_directory: Option<crate::recovery::PrivateDirectory>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Retention {
    // Approval covers the entire authenticated inventory, including checkpoints.
    inventory: (String, BTreeMap<String, String>),
    namespace: String,
    pub reports: Vec<String>,
    pub retained: Vec<Manifest>,
}

impl Retention {
    /// Only persistence archives in this exact namespace can be removed by
    /// dedicated retention. Image archives and checkpoints are never selected.
    pub fn removals(&self) -> BTreeSet<String> {
        let kept = self
            .retained
            .iter()
            .map(|m| format!("{}{}", self.namespace, m.recovery_point))
            .collect::<BTreeSet<_>>();
        self.inventory
            .1
            .iter()
            .filter(|(name, _)| {
                name.starts_with(&self.namespace)
                    && !name.contains(".checkpoint")
                    && !kept.contains(*name)
            })
            .map(|(_, id)| id.clone())
            .collect()
    }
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

// Single-use proof. Only minted after a successful full data read of the
// exact approved catalog. Never persisted or reconstructed from a receipt.
pub struct CheckedRetention(Retention);

impl CheckedRetention {
    pub fn plan(&self) -> &Retention {
        &self.0
    }
}

impl BorgClient {
    pub fn new(repository: &str) -> Result<Self, String> {
        if repository.is_empty() || repository.contains("::") {
            return Err("invalid Borg repository identity".into());
        }
        Ok(Self {
            repository: repository.into(),
            expected_id: None,
            verification: Verification::Full,
            reuse_image: false,
            protected: None,
            retention: crate::policy::Policy::legacy().retention,
            environment: BTreeMap::new(),
            worker: None,
            repository_lock: None,
            ssh_directory: None,
        })
    }

    pub fn matches_policy(
        &self,
        b: &crate::journal::BackupIdentity,
        retention: &crate::policy::Retention,
        point: Option<&String>,
    ) -> bool {
        self.expected_id.as_ref() == Some(&b.repository_id)
            && &self.retention == retention
            && self.protected.as_ref() == point.filter(|s| !s.is_empty())
    }
    pub fn lock_repository(mut self, directory: &Path, wait: bool) -> Result<Option<Self>, String> {
        use fs2::FileExt;
        let lock = std::fs::File::open(directory).map_err(|e| e.to_string())?;
        if let Err(e) = lock.try_lock_exclusive() {
            if e.kind() != std::io::ErrorKind::WouldBlock {
                return Err(e.to_string());
            }
            if !wait {
                return Ok(None);
            }
            eprintln!(
                "backup: {}  waiting for repository",
                self.environment
                    .get("INCUS_BACKUP_SERVICE")
                    .map_or("Borg", String::as_str)
            );
            lock.lock_exclusive().map_err(|e| e.to_string())?;
        }
        self.repository_lock = Some(std::sync::Arc::new(lock));
        Ok(Some(self))
    }
    pub fn protect(mut self, point: Option<String>) -> Self {
        self.protected = point.filter(|p| !p.is_empty());
        self
    }
    pub fn incremental(mut self) -> Self {
        self.verification = Verification::Scheduled;
        self
    }
    pub fn incremental_after_rotation(mut self, archive: String) -> Self {
        self.verification = Verification::AfterRotation(archive);
        self
    }
    pub fn incremental_from(mut self, archive: String) -> Self {
        self.verification = Verification::FromArchive(archive);
        self
    }
    /// Only ordinary signed manual and scheduled runs may opt in. An
    /// incremental pre-rotation volume check still reads the image in full.
    pub fn reuse_verified_image(mut self) -> Self {
        self.reuse_image = true;
        self
    }

    pub(crate) fn reusable_image(
        &self,
        reader: &crate::reader::Reader<'_>,
        identity: &ImageIdentity,
    ) -> Result<Option<ImageReceipt>, String> {
        if self.repository_lock.is_none() || self.expected_id.as_ref() != Some(&reader.id) {
            return Ok(None);
        }
        let Some(mut previous) = Receipt::load(&reader.id) else {
            return Ok(None);
        };
        let Some(receipt) = previous.image.take() else {
            return Ok(None);
        };
        let now = std::time::UNIX_EPOCH
            .elapsed()
            .map_err(|e| e.to_string())?
            .as_secs();
        if self.reuse_image
            && self.verification.accepts(&previous.archive)
            && previous.usable(&reader.id, &reader.archives, now)
            && receipt.matches(identity, now)
        {
            return Ok(Some(receipt));
        }
        // A failed or interrupted full check must not leave an image hint.
        previous.save()?;
        Ok(None)
    }

    pub fn pinned(mut self, id: &str) -> Self {
        self.expected_id = Some(id.into());
        self
    }
    pub fn with_retention(mut self, policy: crate::policy::Retention) -> Self {
        self.retention = policy;
        self
    }
    /// Multiplex only the configured OpenSSH transport, scoped to this client.
    /// Never share a socket with a different credential or a later invocation.
    pub fn reuse_ssh(mut self) -> Result<Self, String> {
        if let Some(ssh) = self
            .environment
            .get("BORG_RSH")
            .cloned()
            .or_else(|| std::env::var("BORG_RSH").ok())
        {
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
    /// Pass credential paths only to the supervised restore frontend.
    pub fn configure_recovery(&self, command: &mut std::process::Command) {
        command
            .envs(&self.environment)
            .env("BORG_REPO", &self.repository);
        if let Some(id) = &self.expected_id {
            command.env("BORG_EXPECTED_REPOSITORY_ID", id);
        }
    }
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
        let create = arguments.first() == Some(&"create")
            && (arguments.contains(&"manifest.json") || arguments.contains(&"image.json"));
        let extract = arguments.first() == Some(&"extract")
            && !arguments.contains(&"--stdout")
            && !arguments.contains(&"--dry-run");
        let helper = if create {
            option_env!("BORG_CREATE_HELPER")
        } else if extract
            || (arguments.first() == Some(&"prune") && arguments.contains(&"--dry-run"))
        {
            option_env!("BORG_READ_HELPER")
        } else {
            None
        };
        let mut command = self.command(helper.unwrap_or("borg"));
        if helper.is_some() && (create || extract) {
            // These adapters reserve stdout for live transfer reports. Capture
            // Borg's own stderr separately to retain the precise failure.
            command.stdout(std::process::Stdio::from(std::io::stderr()));
        }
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

    pub fn initialize_empty(&self) -> Result<(), String> {
        self.run(
            &["init", "--encryption=repokey-blake2", &self.repository],
            None,
        )?;
        Ok(())
    }

    pub fn recovery_key(&self) -> Result<String, String> {
        let helper = option_env!("BORG_RECOVERY_HELPER")
            .ok_or("recovery export requires the packaged runner")?;
        let output = self
            .command(helper)
            .args(["key", "export", &self.repository, "-"])
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err("cannot export encrypted repository key".into());
        }
        let data: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|_| "invalid key export")?;
        let id = self.expected_id.as_ref().ok_or("missing repository pin")?;
        let key = data["export"].as_str().ok_or("missing encrypted key")?;
        if data["repository"]["id"] != *id
            || key.lines().next() != Some(format!("BORG_KEY {id}").as_str())
        {
            return Err("recovery key does not match enrolled repository".into());
        }
        Ok(key.into())
    }
    /// Check reachability and encryption before a service is stopped.
    pub fn preflight(&self) -> Result<(), String> {
        self.repository_archives().map(|_| ())
    }

    /// Read every encrypted archive and data chunk without repairing or pruning.
    pub fn verify_data(&self) -> Result<(), String> {
        self.verify_with_progress(|_| {})
    }

    pub fn verify_with_progress(&self, report: impl Fn(u64)) -> Result<(), String> {
        self.verify_inventory(None, report)
    }

    fn verify_inventory(
        &self,
        approved: Option<&Retention>,
        report: impl Fn(u64),
    ) -> Result<(), String> {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;
        if option_env!("BORG_READ_HELPER").is_none() {
            self.preflight()?;
        }
        let before = if let Some(repo) = &self.expected_id {
            if !crate::recovery::fingerprint(repo) {
                return Err("invalid pinned repository ID".into());
            }
            // Only the enrolled runner holding the per-repository lock owns
            // host evidence. Standalone pinned readers still verify the catalog.
            if self.repository_lock.is_some() {
                clear_receipt(&format!("scrub-{repo}.json"))?;
            }
            Some(self.repository_inventory(true)?)
        } else {
            None
        };
        if approved.is_some_and(|plan| before.as_ref() != Some(&plan.inventory)) {
            return Err("retention inventory changed before verification".into());
        }
        // Invalidate the reuse hint before a scrub. A failure or interruption
        // must not let the next scheduled backup trust the affected chunks.
        let prior = if let (Some(_), Some((repo, _))) = (&self.repository_lock, &before) {
            Receipt::take(repo)?
        } else {
            None
        };
        // The separate check process streams counters to the parent while
        // human-readable progress and Borg diagnostics go directly to stderr.
        let mut child = self
            .command(option_env!("BORG_READ_HELPER").unwrap_or("borg"))
            .args(["check", "--verify-data", &self.repository])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot execute Borg: {e}"))?;
        let stream = BufReader::new(child.stdout.take().unwrap());
        let result = stream.lines().try_for_each(|line| {
            if let Some(bytes) = line?.strip_prefix("rx ").and_then(|s| s.parse().ok()) {
                report(bytes);
            }
            Ok::<_, std::io::Error>(())
        });
        let status = child
            .wait()
            .map_err(|e| format!("wait for Borg check: {e}"))?;
        result.map_err(|e| format!("read Borg progress: {e}"))?;
        if !status.success() {
            return Err(format!(
                "Borg check failed ({status}). See the verification diagnostics above."
            ));
        }
        if let Some((repo, inventory)) = before {
            if self.repository_inventory(true)? != (repo.clone(), inventory.clone()) {
                return Err("inventory changed during full verification".into());
            }
            if self.repository_lock.is_none() {
                return Ok(());
            }
            let checked = RepositoryCheck::new(&repo, &inventory)?;
            save_receipt(&format!("scrub-{repo}.json"), &checked)?;
            if let Some(mut receipt) = prior {
                if receipt.repository == repo
                    && inventory.get(&receipt.archive) == Some(&receipt.id)
                {
                    receipt.full_read = checked.time;
                    receipt.save()?;
                }
            }
        }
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
        self.retention(host, only, dry_run, None, None)
    }

    pub fn apply_retention(
        &self,
        host: &str,
        only: Option<&str>,
        approved: &Retention,
    ) -> Result<Retention, String> {
        self.retention(host, only, false, Some(approved), None)
    }

    pub fn check_retention(
        &self,
        plan: Retention,
        report: impl Fn(u64),
    ) -> Result<CheckedRetention, String> {
        self.verify_inventory(Some(&plan), report)?;
        Ok(CheckedRetention(plan))
    }

    pub fn apply_checked(
        &self,
        host: &str,
        name: &str,
        approved: &Retention,
        checked: CheckedRetention,
    ) -> Result<Retention, String> {
        if self.expected_id.as_ref() != Some(&checked.0.inventory.0) || &checked.0 != approved {
            return Err("retention decisions changed since verification".into());
        }
        self.retention(host, Some(name), false, Some(approved), Some(checked))
    }

    fn retention(
        &self,
        host: &str,
        only: Option<&str>,
        dry_run: bool,
        approved: Option<&Retention>,
        checked: Option<CheckedRetention>,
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
        // In dedicated repositories apply the approved preview by exact ID.
        // This preserves lifecycle points independently of Borg's time tiers.
        if self.expected_id.is_some() && !dry_run {
            let plan = approved.ok_or("per-instance pruning requires an approved preview")?;
            let keep = plan
                .retained
                .iter()
                .map(|m| &m.recovery_point)
                .collect::<BTreeSet<_>>();
            let to_delete = manifests
                .iter()
                .filter(|(_, m)| !keep.contains(&m.recovery_point))
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>();
            if checked.is_none() {
                self.verify_data()?;
            }
            if !to_delete.is_empty() {
                let mut args = vec!["delete", &self.repository];
                args.extend(to_delete.iter().map(String::as_str));
                self.guarded_mutation(&args,&serde_json::json!({"repository_id":inventory.0,"archives":inventory.1,"points":to_delete,"images":[]}))?;
            }
            let mut expected = inventory.clone();
            for name in &to_delete {
                expected.1.remove(name);
            }
            if self.repository_inventory(true)? != expected {
                return Err("unexpected archive inventory after retention".into());
            }
            return Ok(Retention {
                inventory,
                namespace,
                reports: vec![format!("Pruned {} recovery points", to_delete.len())],
                retained: plan.retained.clone(),
            });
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
            let flags = self.retention.flags()?;
            let mut args = vec!["prune", "--list", "--log-json"];
            args.extend(flags.iter().map(String::as_str));
            args.extend(["--glob-archives", &pattern]);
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
        if let Some(point) = &self.protected {
            let (name, _) = manifests
                .iter()
                .find(|(_, m)| &m.recovery_point == point)
                .ok_or("protected lifecycle archive missing")?;
            retained.insert(name.clone());
            reports.push(format!(
                "Keep lifecycle backup {name} regardless of time tiers"
            ));
        }
        if let Some(repo) = &self.expected_id {
            if let Some(baseline) = Receipt::load(repo) {
                if baseline.repository != *repo
                    || inventory.1.get(&baseline.archive) != Some(&baseline.id)
                {
                    return Err("verification baseline changed. Investigate before pruning".into());
                }
                if manifests.contains_key(&baseline.archive) {
                    retained.insert(baseline.archive);
                }
            }
        }
        if self.expected_id.is_some() && !manifests.is_empty() && retained.is_empty() {
            return Err("retention would remove all recovery points".into());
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

    pub fn committed_manifest(
        &self,
        journal: &Journal,
        host: &str,
        stage: Option<&Path>,
    ) -> Result<Manifest, String> {
        journal.validate()?;
        if journal.phase != Phase::Archived || !safe_name(host) {
            return Err("cleanup requires an archived recovery point".into());
        }
        let name = format!(
            "{host}--{}--{}--{}",
            journal.project, journal.instance, journal.recovery_point
        );
        let (manifest, receipt) = self.with_reader(false, |reader| {
            let inspection = crate::timed("verifying committed persistence archive", || {
                reader.inspect(&name, "manifest.json", false, stage.is_none())
            })?;
            let manifest: Manifest = serde_json::from_str(&inspection.metadata)
                .map_err(|e| format!("read committed manifest: {e}"))?;
            manifest.validate(journal, host)?;
            crate::timed("verifying root image archive", || {
                reader.image(&manifest.recovery_metadata.root_image, true)
            })?;
            let image = VerifiedImage::fresh(
                reader.image_identity(&manifest.recovery_metadata.image_archive)?,
            )?;
            let receipt = stage
                .map(|path| {
                    reader.verify_capture(&name, &manifest, &Verification::Full, path, &image)
                })
                .transpose()?;
            Ok((manifest, receipt))
        })?;
        if let Some(receipt) = receipt {
            receipt.save()?;
        }
        Ok(manifest)
    }

    pub fn compare_snapshot(
        &self,
        record: &crate::rolling::Record,
        stage: &Path,
    ) -> Result<(), String> {
        let m = &record.manifest;
        let archive = format!("{}--prod--{}--{}", m.host, m.instance, m.recovery_point);
        let repo = &m
            .binding
            .as_ref()
            .ok_or("missing capture binding")?
            .repository_id;
        // A mismatch must not authorize further reuse. A successful comparison
        // refreshes only the local timestamp, never remote readback evidence.
        let prior = Receipt::take(repo)?;
        self.with_reader(false, |reader| {
            if reader.id != *repo || reader.archives.get(&archive) != Some(&record.archive_id) {
                return Err("retained archive missing or replaced".into());
            }
            let inspection = reader.inspect_against(
                &archive,
                "manifest.json",
                true,
                false,
                None,
                Some((stage, false)),
            )?;
            crate::reader::Reader::validate_inspection(inspection, m)
        })?;
        if let Some(mut r) = prior
            .filter(|r| r.repository == *repo && r.archive == archive && r.id == record.archive_id)
        {
            r.full_source = std::time::UNIX_EPOCH
                .elapsed()
                .map_err(|e| e.to_string())?
                .as_secs();
            r.save()?;
        }
        Ok(())
    }

    pub(crate) fn verify_archive(&self, archive: &str, manifest: &Manifest) -> Result<(), String> {
        self.with_reader(false, |reader| {
            reader.check_archive(archive, manifest, false)
        })
    }
}

// Separate from a single capture's reuse hint. Only a completed repository
// scrub with unchanged inventory can supply a date for operator review.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RepositoryCheck {
    pub repository: String,
    pub time: u64,
    pub catalog: String,
}
impl RepositoryCheck {
    fn new(repo: &str, inventory: &BTreeMap<String, String>) -> Result<Self, String> {
        let bytes = serde_json::to_vec(inventory).map_err(|e| e.to_string())?;
        Ok(Self {
            repository: repo.into(),
            time: std::time::UNIX_EPOCH
                .elapsed()
                .map_err(|e| e.to_string())?
                .as_secs(),
            catalog: format!("{:x}", Sha256::digest(bytes)),
        })
    }
    pub fn load(repo: &str) -> Option<Self> {
        if !crate::recovery::fingerprint(repo) {
            return None;
        }
        let data = fs::read(format!("/var/lib/incus-backup/scrub-{repo}.json")).ok()?;
        let checked: Self = serde_json::from_slice(&data).ok()?;
        let now = std::time::UNIX_EPOCH.elapsed().ok()?.as_secs();
        checked.valid_for(repo, now).then_some(checked)
    }
    fn valid_for(&self, repo: &str, now: u64) -> bool {
        self.repository == repo
            && (1..=now).contains(&self.time)
            && crate::recovery::fingerprint(&self.catalog)
    }
}

fn clear_receipt(name: &str) -> Result<(), String> {
    let dir = Path::new("/var/lib/incus-backup");
    match fs::remove_file(dir.join(name)) {
        Ok(()) => fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

// A receipt is only a bounded reuse hint. Keep its original full-read time
// across increments and publish it after the authenticated reader exits.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    repository: String,
    archive: String,
    id: String,
    full_read: u64,
    #[serde(default)]
    full_source: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<ImageReceipt>,
}
/// Local evidence for the last full baseline. Never a live repository check.
pub fn verification_baseline(repo: &str, archive: &str) -> Option<(u64, String)> {
    let r = Receipt::load(repo)?;
    (r.repository == repo && r.archive == archive).then_some((r.full_read, r.id))
}
impl Receipt {
    fn take(repo: &str) -> Result<Option<Self>, String> {
        let receipt = Self::load(repo);
        clear_receipt(&format!("verified-{repo}.json"))?;
        Ok(receipt)
    }
    fn load(repo: &str) -> Option<Self> {
        fs::read(format!("/var/lib/incus-backup/verified-{}.json", repo))
            .ok()
            .and_then(|data| serde_json::from_slice::<Receipt>(&data).ok())
            .filter(|receipt| receipt.repository == repo)
    }
    fn usable(&self, repo: &str, inventory: &BTreeMap<String, String>, now: u64) -> bool {
        self.repository == repo
            && inventory.get(&self.archive) == Some(&self.id)
            && now
                .checked_sub(self.full_read)
                .is_some_and(|age| age < 40 * 86400)
    }
    fn save(&self) -> Result<(), String> {
        save_receipt(&format!("verified-{}.json", self.repository), self)
    }
}
fn save_receipt(name: &str, receipt: &impl Serialize) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let root = Path::new("/var/lib/incus-backup");
    let path = root.join(name);
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut file, receipt).map_err(|e| e.to_string())?;
    file.sync_all()
        .and_then(|_| fs::rename(&tmp, &path))
        .and_then(|_| fs::File::open(root)?.sync_all())
        .map_err(|e| e.to_string())
}
impl crate::reader::Reader<'_> {
    fn verify_capture(
        &mut self,
        archive: &str,
        manifest: &Manifest,
        verification: &Verification,
        stage: &Path,
        image: &VerifiedImage,
    ) -> Result<Receipt, String> {
        let now = std::time::UNIX_EPOCH
            .elapsed()
            .map_err(|e| e.to_string())?
            .as_secs();
        let receipt = Receipt::take(&self.id)?;
        let previous = match receipt {
            _ if matches!(verification, Verification::Full) => None,
            Some(r) if r.archive == archive || !verification.accepts(&r.archive) => {
                eprintln!(
                    "Reading the full archive. Receipt does not match the required predecessor."
                );
                None
            }
            Some(r) if !r.usable(&self.id, &self.archives, now) => {
                let reason = if self.archives.get(&r.archive) != Some(&r.id) {
                    "Previous archive missing or changed"
                } else {
                    "Full baseline expired or dated in the future"
                };
                eprintln!("No recent verified baseline. Reading the full archive. {reason}.");
                None
            }
            Some(r) => Some(r),
            None => {
                eprintln!("No recent verified baseline. Reading the full archive.");
                None
            }
        };
        let reusable_source = previous.as_ref().filter(|r| {
            r.full_source > 0
                && r.archive
                    .strip_prefix(&format!("{}--prod--{}--", manifest.host, manifest.instance))
                    .and_then(|point| crate::rolling::read(&manifest.instance, point).ok())
                    .is_some_and(|prior| {
                        prior.archive_id == r.id
                            && prior
                                .manifest
                                .binding
                                .as_deref()
                                .zip(manifest.binding.as_deref())
                                .is_some_and(|(old, new)| verification.same_source(old, new))
                            && verification.same_ownership(
                                &prior.manifest.recovery_metadata.ownership_mapping,
                                &manifest.recovery_metadata.ownership_mapping,
                            )
                            && prior.manifest.recovery_metadata.persistence_devices
                                == manifest.recovery_metadata.persistence_devices
                            && prior.manifest.volumes.len() == manifest.volumes.len()
                            && prior.manifest.volumes.iter().all(|v| {
                                manifest.volumes.iter().any(|m| {
                                    m.pool == v.pool
                                        && m.source == v.source
                                        && m.mount == v.mount
                                        && m.dataset == v.dataset
                                        && m.archive_path == v.archive_path
                                })
                            })
                            && prior.check().is_ok()
                    })
                && now
                    .checked_sub(r.full_source)
                    .is_some_and(|age| age < 7 * 86400)
        });
        if previous.is_some() && reusable_source.is_none() {
            eprintln!("Hashing the entire local snapshot. The seven-day comparison expired or retained volume evidence is unavailable or changed.");
        }
        let identity = &image.receipt.identity;
        let reuse = image.reused
            && image.receipt.matches(identity, now)
            && previous.as_ref().and_then(|r| r.image.as_ref()) == Some(&image.receipt);
        let proof = if image.reused && !reuse {
            // The prior point or receipt expired or disappeared during upload.
            crate::timed("rechecking root image archive", || {
                self.image(&manifest.recovery_metadata.root_image, true)
            })?;
            VerifiedImage::fresh(identity.clone())?.receipt
        } else {
            image.receipt.clone()
        };
        let inspection = self.inspect_against(
            archive,
            "manifest.json",
            true,
            true,
            previous
                .as_ref()
                .map(|r| (r.archive.as_str(), reuse.then_some(identity.name.as_str()))),
            Some((stage, reusable_source.is_some())),
        )?;
        Self::validate_inspection(inspection, manifest)?;
        if reuse {
            crate::image_cached();
        }
        Ok(Receipt {
            repository: self.id.clone(),
            archive: archive.into(),
            id: self.archives[archive].clone(),
            full_source: reusable_source.map_or(now, |r| r.full_source),
            full_read: previous.map_or(now, |r| r.full_read),
            image: Some(proof),
        })
    }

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
        let (checked, exists) =
            crate::timed("ensuring exact root image is retained off-host", || {
                self.prepare_image(
                    &journal.project,
                    &manifest.recovery_metadata.root_image,
                    &archive,
                    verified,
                )
            })?;
        let image = &checked.receipt.identity;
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
        let receipt = crate::timed("verifying persistence archive", || {
            self.with_reader(false, |reader| {
                if reader.image_identity(&manifest.recovery_metadata.image_archive)? != *image {
                    return Err("root image changed during backup".into());
                }
                if self.expected_id.is_some() {
                    reader
                        .verify_capture(
                            &archive,
                            &manifest,
                            if exists {
                                &Verification::Full
                            } else {
                                &self.verification
                            },
                            stage,
                            &checked,
                        )
                        .map(Some)
                } else {
                    reader
                        .check_archive(&archive, &manifest, true)
                        .map(|_| None)
                }
            })
        })?;
        if let Some(receipt) = receipt {
            receipt.save()?;
        }
        verified.0.insert(image.name.clone(), checked);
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
    fn scrub_hint_requires_canonical_catalog_current_repo_and_past_date() {
        let inventory = BTreeMap::from([("b".into(), "2".into()), ("a".into(), "1".into())]);
        let mut check = RepositoryCheck::new("repo", &inventory).unwrap();
        assert_eq!(
            check.catalog,
            "21f76dfbfe6dfe21f762080ef484112cf2952974cef30741fd1931e1c6d92112"
        );
        assert!(check.valid_for("repo", check.time));
        assert!(!check.valid_for("other", check.time));
        assert!(!check.valid_for("repo", check.time - 1));
        check.catalog = "invalid".into();
        assert!(!check.valid_for("repo", check.time));
    }
    #[test]
    fn archive_version_follows_incus_config_and_never_renders_invalid_metadata() {
        let mut props = BTreeMap::new();
        assert_eq!(release_label(archived_version(&props)), "legacy");
        props.insert("user.service.version".into(), "1.0.2".into());
        assert_eq!(release_label(archived_version(&props)), "1.0.2");
        props.insert("image.user.service.version".into(), "2.0.1".into());
        assert_eq!(release_label(archived_version(&props)), "2.0.1");
        assert_eq!(release_label(Some("1.2.3\nfoo")), "invalid");
    }
    #[test]
    fn rotation_cannot_use_an_unrelated_receipt() {
        let mode = Verification::FromArchive("expected".into());
        assert!(mode.accepts("expected"));
        assert!(!mode.accepts("other"));
        assert!(!Verification::Full.accepts("expected"));
    }
    #[test]
    fn only_rotation_can_reuse_local_comparison_after_root_change() {
        use crate::journal::BackupIdentity;
        let old = BackupIdentity {
            service_id: "service".into(),
            repository_id: "repo".into(),
            revision: "rev1".into(),
            image: "image1".into(),
        };
        let mut new = BackupIdentity {
            revision: "rev2".into(),
            image: "image2".into(),
            ..old.clone()
        };
        let rotation = Verification::AfterRotation("pinned".into());
        assert!(rotation.accepts("pinned"));
        assert!(!rotation.accepts("other"));
        assert!(rotation.same_source(&old, &new));
        assert!(!Verification::FromArchive("pinned".into()).same_source(&old, &new));
        assert!(!Verification::Scheduled.same_source(&old, &new));
        new.service_id = "different".into();
        assert!(!rotation.same_source(&old, &new));
        new.service_id = old.service_id.clone();
        new.repository_id = "different".into();
        assert!(!rotation.same_source(&old, &new));
    }
    #[test]
    fn only_pinned_rotations_ignore_idmap_bookkeeping() {
        let rotation = Verification::AfterRotation("prior".into());
        let mut old = BTreeMap::from([
            ("volatile.idmap.next".into(), "mapping".into()),
            ("volatile.last_state.idmap".into(), "[]".into()),
        ]);
        let mut new = BTreeMap::new();
        assert!(!rotation.same_ownership(&old, &new));
        for m in [&mut old, &mut new] {
            m.insert("volatile.idmap.current".into(), "mapping".into());
        }
        assert!(rotation.same_ownership(&old, &new));
        assert!(!Verification::Scheduled.same_ownership(&old, &new));
        for key in [
            "security.privileged",
            "volatile.idmap.current",
            "volatile.idmap.base",
            "raw.idmap",
        ] {
            let mut changed = new.clone();
            changed.insert(key.into(), "different".into());
            assert!(!rotation.same_ownership(&old, &changed));
        }
    }
    #[test]
    fn receipt_requires_current_id_and_recent_full_read() {
        let r = Receipt {
            repository: "repo".into(),
            archive: "a".into(),
            id: "id".into(),
            full_read: 100,
            full_source: 100,
            image: None,
        };
        let inventory = BTreeMap::from([("a".into(), "id".into())]);
        assert!(r.usable("repo", &inventory, 101));
        assert!(!r.usable("repo", &inventory, 99));
        assert!(!r.usable("repo", &inventory, 100 + 40 * 86400));
        assert!(!r.usable("other", &inventory, 101));
        assert!(!r.usable("repo", &BTreeMap::new(), 101));
        assert!(!r.usable("repo", &BTreeMap::from([("a".into(), "other".into())]), 101));
    }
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
