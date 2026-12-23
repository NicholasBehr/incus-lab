//! Recovery catalog and separately retained, immutable Incus build images.
//! Image archives are outside the per-service retention namespace. Keeping an
//! unreferenced image is preferable to invalidating a retained recovery point.
use crate::archive::{BorgClient, Manifest};
use crate::journal::{Journal, Phase, SnapshotIntent};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImageRecord {
    pub schema_version: u32,
    pub fingerprint: String,
    pub instance_type: String,
    pub properties: BTreeMap<String, String>,
    /// Metadata first, optional split root second: Incus hashes this byte stream.
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryPoint {
    pub archive: String,
    pub manifest: Manifest,
    pub image_retained: bool,
}

pub(crate) struct RestoreSource {
    pub repository_id: String,
    pub archive_id: String,
    pub image_id: Option<String>,
    pub point: RecoveryPoint,
    pub instance: serde_json::Value,
}

fn checkpoint(archive: &str) -> bool {
    archive.ends_with(".checkpoint")
        || archive
            .rsplit_once(".checkpoint.")
            .is_some_and(|(_, tail)| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
}

pub type HistoryEntry = (RecoveryPoint, Result<(), String>);

pub struct PrivateDirectory(pub PathBuf);
impl PrivateDirectory {
    pub fn new(prefix: &str) -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let path = Path::new("/var/tmp").join(format!("{prefix}-{}-{nonce}", std::process::id()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}
impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
pub fn image_archive(value: &str) -> Result<String, String> {
    if !fingerprint(value) {
        return Err("invalid root image fingerprint".into());
    }
    Ok(format!("incus-image--sha256-{value}"))
}
fn check_files(files: &[String]) -> Result<(), String> {
    if !(1..=2).contains(&files.len())
        || ![
            "image",
            "image.tar",
            "image.tar.gz",
            "image.tar.xz",
            "image.tar.zst",
            "image.tar.bz2",
        ]
        .contains(&files[0].as_str())
        || files.len() == 2
            && !["image.root", "image.rootfs", "image.rootfs.qcow2"].contains(&files[1].as_str())
    {
        return Err("unexpected Incus image export file set".into());
    }
    Ok(())
}
fn check_record(record: &ImageRecord, expected: &str) -> Result<(), String> {
    if record.schema_version != 1
        || record.fingerprint != expected
        || !fingerprint(expected)
        || !matches!(
            record.instance_type.as_str(),
            "container" | "virtual-machine"
        )
    {
        return Err("retained image identity mismatch".into());
    }
    check_files(&record.files)
}
/// Hash without loading the image/rootfs into memory.
pub fn check_image_files(directory: &Path, record: &ImageRecord) -> Result<(), String> {
    check_record(record, &record.fingerprint)?;
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        let mut input = child.stdin.take().ok_or("missing hash input")?;
        for name in &record.files {
            let path = directory.join(name);
            if !fs::symlink_metadata(&path)
                .map_err(|e| e.to_string())?
                .is_file()
            {
                return Err("image export is not a regular file".into());
            }
            io::copy(
                &mut File::open(path).map_err(|e| e.to_string())?,
                &mut input,
            )
            .map_err(|e| e.to_string())?;
        }
        input.flush().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    result?;
    if !output.status.success()
        || String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            != Some(record.fingerprint.as_str())
    {
        return Err("exported image bytes do not match the recorded Incus fingerprint".into());
    }
    Ok(())
}

pub fn validate_manifest(manifest: &Manifest, archive: &str) -> Result<(), String> {
    if !safe_name(&manifest.host)
        || !safe_name(&manifest.instance)
        || !safe_name(&manifest.recovery_point)
        || !manifest.recovery_point.starts_with("backup-guests-")
        || !matches!(manifest.project.as_str(), "prod" | "test")
        || !matches!(
            manifest.instance_type.as_str(),
            "container" | "virtual-machine"
        )
        || archive
            != format!(
                "{}--{}--{}--{}",
                manifest.host, manifest.project, manifest.instance, manifest.recovery_point
            )
        || !(1..=2).contains(&manifest.volumes.len())
    {
        return Err("invalid recovery archive identity".into());
    }
    let journal = Journal {
        binding: manifest.binding.as_deref().cloned(),
        window: None,
        schema_version: 1,
        project: manifest.project.clone(),
        instance: manifest.instance.clone(),
        instance_kind: manifest.instance_type.clone(),
        instance_id: "archive-validation".into(),
        original_status: manifest.original_status.clone(),
        recovery_point: manifest.recovery_point.clone(),
        snapshots: manifest
            .volumes
            .iter()
            .map(|v| SnapshotIntent {
                pool: v.pool.clone(),
                volume: v.source.clone(),
                snapshot: v.snapshot.clone(),
            })
            .collect(),
        phase: Phase::Archived,
    };
    journal.validate()?;
    manifest.validate(&journal, &manifest.host)?;
    if !manifest.volumes.iter().any(|v| v.mount == "/persist") {
        return Err("archive lacks primary persistence".into());
    }
    Ok(())
}

/// All metadata in a selection must come from the same Borg transaction.
pub(crate) struct RecoveryCatalog {
    pub repository: String,
    pub archives: BTreeMap<String, String>,
    pub points: Vec<RecoveryPoint>,
}

impl BorgClient {
    fn target(&self, archive: &str) -> Result<String, String> {
        if !safe_name(archive) {
            return Err("unsafe archive name".into());
        }
        Ok(format!("{}::{archive}", self.repository))
    }
    pub fn recovery_catalog(&self) -> Result<Vec<RecoveryPoint>, String> {
        Ok(self.recovery_points(None)?.points)
    }

    pub(crate) fn recovery_points(&self, only: Option<&str>) -> Result<RecoveryCatalog, String> {
        self.with_reader(false, |reader| {
            Ok(RecoveryCatalog {
                points: reader.catalog(only, false)?,
                repository: reader.id.clone(),
                archives: std::mem::take(&mut reader.archives),
            })
        })
    }

    pub fn retained_image(&self, value: &str) -> Result<ImageRecord, String> {
        self.with_reader(false, |reader| reader.image(value, false))
    }

    pub fn history(&self, only: Option<&str>, verify: bool) -> Result<Vec<HistoryEntry>, String> {
        self.with_reader(false, |reader| {
            let points = reader.catalog(only, !verify)?;
            let mut images = BTreeMap::new();
            if !verify {
                let roots: Vec<_> = points
                    .iter()
                    .filter(|p| p.image_retained)
                    .map(|p| &p.manifest.recovery_metadata.root_image)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                for group in roots.chunks(crate::reader::MANIFEST_BATCH) {
                    let names = group
                        .iter()
                        .map(|root| image_archive(root))
                        .collect::<Result<Vec<_>, _>>()?;
                    reader.prefetch_images(&names)?;
                    for &root in group {
                        images.insert(root.clone(), reader.image(root, false));
                    }
                }
            }
            let mut results = Vec::new();
            for point in points {
                let m = &point.manifest;
                let root = &m.recovery_metadata.root_image;
                let image = images
                    .entry(root.clone())
                    .or_insert_with(|| reader.image(root, verify));
                let checked = (|| {
                    if image.as_ref().map_err(Clone::clone)?.instance_type != m.instance_type {
                        return Err("image and recovery point guest types differ".into());
                    }
                    if verify {
                        reader.check_archive(&point.archive, m, true)?;
                    }
                    Ok(())
                })();
                results.push((point, checked));
            }
            Ok(results)
        })
    }
}

#[derive(Default)]
pub struct VerifiedImages(pub(crate) BTreeMap<String, VerifiedImage>);

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageReceipt {
    policy_version: u32,
    pub(crate) identity: ImageIdentity,
    checked: u64,
}

impl ImageReceipt {
    const VERSION: u32 = 1;

    // The canonical archive name embeds the exact immutable Incus fingerprint.
    pub(crate) fn matches(&self, image: &ImageIdentity, now: u64) -> bool {
        self.policy_version == Self::VERSION
            && self.identity == *image
            && self.checked != 0
            && now
                .checked_sub(self.checked)
                .is_some_and(|age| age < 40 * 86400)
    }
}

// Keep the provenance of the check until post-commit revalidation. Never
// roll the original image read time forward on an incremental capture.
#[derive(Clone)]
pub(crate) struct VerifiedImage {
    pub(crate) receipt: ImageReceipt,
    pub(crate) reused: bool,
}
impl VerifiedImage {
    pub(crate) fn fresh(identity: ImageIdentity) -> Result<Self, String> {
        let checked = UNIX_EPOCH.elapsed().map_err(|e| e.to_string())?.as_secs();
        Ok(Self {
            receipt: ImageReceipt {
                policy_version: ImageReceipt::VERSION,
                identity,
                checked,
            },
            reused: false,
        })
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageIdentity {
    pub(crate) repository: String,
    pub(crate) name: String,
    pub(crate) archive: String,
}

impl crate::reader::Reader<'_> {
    pub(crate) fn image_identity(&self, name: &str) -> Result<ImageIdentity, String> {
        Ok(ImageIdentity {
            repository: self.id.clone(),
            name: name.to_owned(),
            archive: self
                .archives
                .get(name)
                .ok_or("missing root image archive")?
                .clone(),
        })
    }

    fn catalog(&mut self, only: Option<&str>, shallow: bool) -> Result<Vec<RecoveryPoint>, String> {
        let mut result = Vec::new();
        let candidate = only.map(|name| format!("--prod--{name}--backup-guests-"));
        let mut names = Vec::new();
        for archive in self.archives.keys() {
            // Borg may leave committed checkpoint archives after an interrupted
            // create. They are not complete service recovery points.
            if checkpoint(archive)
                || !archive.contains("--prod--")
                || candidate
                    .as_ref()
                    .is_some_and(|part| !archive.contains(part))
            {
                continue;
            }
            if !safe_name(archive) {
                return Err("unsafe archive name".into());
            }
            names.push(archive.clone());
        }
        for chunk in names.chunks(crate::reader::MANIFEST_BATCH) {
            for (archive, manifest) in chunk.iter().zip(self.read_manifests(chunk, shallow)?) {
                // Delimiters may occur inside a service name. Only authenticated
                // manifest classification decides whether this is production history.
                if manifest.project != "prod" || only.is_some_and(|name| manifest.instance != name)
                {
                    continue;
                }
                let retained = self
                    .archives
                    .contains_key(&manifest.recovery_metadata.image_archive);
                result.push(RecoveryPoint {
                    archive: archive.clone(),
                    manifest,
                    image_retained: retained,
                });
            }
        }
        result.sort_by_key(|p| {
            std::cmp::Reverse(p.manifest.recovery_metadata.capture_timestamp_unix)
        });
        Ok(result)
    }
    pub(crate) fn image(&mut self, value: &str, verify: bool) -> Result<ImageRecord, String> {
        let inspection = self.inspect(&image_archive(value)?, "image.json", true, verify)?;
        let record: ImageRecord =
            serde_json::from_str(&inspection.metadata).map_err(|e| e.to_string())?;
        check_record(&record, value)?;
        // Only plain files in a flat directory may be extracted as an image.
        let expected: BTreeSet<_> = record
            .files
            .iter()
            .map(String::as_str)
            .chain(["image.json"])
            .collect();
        let mut found = BTreeSet::new();
        for item in inspection.items {
            let path = item.path;
            if item.kind != "-"
                || item.source.is_some_and(|s| !s.is_empty())
                || !expected.contains(path.as_str())
                || !found.insert(path)
            {
                return Err("unsafe image archive contents".into());
            }
        }
        if found.iter().map(String::as_str).collect::<BTreeSet<_>>() != expected {
            return Err("incomplete image archive".into());
        }
        Ok(record)
    }
}

impl BorgClient {
    pub fn verify_recovery_image(&self, manifest: &Manifest) -> Result<(), String> {
        let metadata = &manifest.recovery_metadata;
        if metadata.image_archive != image_archive(&metadata.root_image)? {
            return Err("image reference mismatch".into());
        }
        self.with_reader(false, |reader| {
            reader.image(&metadata.root_image, true).map(|_| ())
        })
    }
    /// Start capture only after validating the encrypted inventory. Use the
    /// same read phase for speculative image verification while Incus works.
    /// The staged manifest selects the image and create rechecks it under lock.
    pub fn preflight_capture(
        &self,
        value: Option<&str>,
        verified: &mut VerifiedImages,
        start: impl FnOnce(),
    ) -> Result<(), String> {
        let Some(value) =
            value.filter(|v| fingerprint(v) && option_env!("BORG_CREATE_HELPER").is_some())
        else {
            self.preflight()?;
            start();
            return Ok(());
        };
        let name = image_archive(value)?;
        let identity = self.with_reader(false, |reader| {
            start();
            if !reader.archives.contains_key(&name) {
                return Ok(None);
            }
            let identity = reader.image_identity(&name)?;
            if let Some(receipt) = self.reusable_image(reader, &identity)? {
                // The writer checks the exact archive ID again. The persistence
                // comparison checks image chunks in the same live index pass.
                crate::timed("checking retained root image metadata", || {
                    reader.image(value, false)
                })?;
                return Ok(Some(VerifiedImage {
                    receipt,
                    reused: true,
                }));
            }
            crate::timed("verifying planned root image", || reader.image(value, true))?;
            VerifiedImage::fresh(identity).map(Some)
        })?;
        if let Some(identity) = identity {
            verified.0.insert(name, identity);
        }
        Ok(())
    }

    /// Reuse only the image checked by this run's authenticated preflight.
    /// Check the binding again after committing the data.
    pub(crate) fn prepare_image(
        &self,
        project: &str,
        value: &str,
        data_archive: &str,
        verified: &VerifiedImages,
    ) -> Result<(VerifiedImage, bool), String> {
        if !matches!(project, "prod" | "test") {
            return Err("invalid image project".into());
        }
        let reference = image_archive(value)?;
        if option_env!("BORG_CREATE_HELPER").is_some() {
            if let Some(identity) = verified.0.get(&reference) {
                // The native create transaction checks both the image
                // identity and whether a previous upload already committed.
                return Ok((identity.clone(), false));
            }
        }
        if let Some(found) = self.with_reader(false, |reader| {
            if !reader.archives.contains_key(&reference) {
                return Ok(None);
            }
            let identity = reader.image_identity(&reference)?;
            crate::timed("verifying retained root image archive", || {
                reader.image(value, true)
            })?;
            Ok(Some((
                VerifiedImage::fresh(identity)?,
                reader.archives.contains_key(data_archive),
            )))
        })? {
            return Ok(found);
        }
        let metadata: serde_json::Value=crate::incus_api::query(&format!("/1.0/images/{value}?project={project}")).map_err(|e|format!("exact root image {value} unavailable; retain/import it before retrying backup: {e}"))?;
        if metadata["fingerprint"] != value {
            return Err("local image fingerprint mismatch".into());
        }
        let directory = PrivateDirectory::new("backup-guests-image")?;
        crate::timed("exporting exact Incus root image", || {
            let output = Command::new("incus")
                .args([
                    "--force-local",
                    "--project",
                    project,
                    "image",
                    "export",
                    value,
                ])
                .arg(directory.0.join("image"))
                .output()
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "image export failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            Ok(())
        })?;
        let mut files: Vec<_> = fs::read_dir(&directory.0)
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        // Metadata precedes the split root, independent of extension sorting.
        files.sort_by_key(|name| (name.starts_with("image.root"), name.clone()));
        let record = ImageRecord {
            schema_version: 1,
            fingerprint: value.into(),
            instance_type: metadata["type"]
                .as_str()
                .ok_or("missing image type")?
                .into(),
            properties: serde_json::from_value(metadata["properties"].clone())
                .map_err(|e| e.to_string())?,
            files,
        };
        self.upload_image(&directory.0, &record, data_archive)
    }
    /// Public for synthetic Borg round-trip tests and offline image escrow.
    pub fn retain_exported_image(
        &self,
        directory: &Path,
        record: &ImageRecord,
    ) -> Result<String, String> {
        self.upload_image(directory, record, "")?;
        image_archive(&record.fingerprint)
    }

    fn upload_image(
        &self,
        directory: &Path,
        record: &ImageRecord,
        data_archive: &str,
    ) -> Result<(VerifiedImage, bool), String> {
        check_image_files(directory, record)?;
        let reference = image_archive(&record.fingerprint)?;
        if !self.repository_archives()?.contains(&reference) {
            fs::write(
                directory.join("image.json"),
                serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            let target = self.target(&reference)?;
            let mut args = vec!["create", "--compression", "zstd,3", &target, "image.json"];
            args.extend(record.files.iter().map(String::as_str));
            crate::timed("uploading root image archive", || {
                self.run(&args, Some(directory))
            })?;
        }
        crate::timed("verifying uploaded root image archive", || {
            self.with_reader(false, |reader| {
                if reader.image(&record.fingerprint, true)? != *record {
                    return Err("existing image archive has different metadata".into());
                }
                Ok((
                    VerifiedImage::fresh(reader.image_identity(&reference)?)?,
                    reader.archives.contains_key(data_archive),
                ))
            })
        })
    }
    pub fn extract_image(&self, value: &str, directory: &Path) -> Result<ImageRecord, String> {
        empty_private_directory(directory)?;
        let record = self.retained_image(value)?;
        let target = self.target(&image_archive(value)?)?;
        self.run(&["check", "--verify-data", &target], None)?;
        self.run(&["extract", "--sparse", &target], Some(directory))?;
        check_image_files(directory, &record)?;
        Ok(record)
    }
    pub(crate) fn restore_source(&self, archive: &str) -> Result<RestoreSource, String> {
        if !safe_name(archive) || checkpoint(archive) {
            return Err("invalid recovery archive".into());
        }
        self.with_reader(false, |reader| {
            let (inspection, instance) = reader.restore_inspection(archive)?;
            let manifest: Manifest =
                serde_json::from_str(&inspection.metadata).map_err(|e| e.to_string())?;
            validate_manifest(&manifest, archive)?;
            reader.validate_binding(&manifest)?;
            crate::reader::Reader::validate_inspection(inspection, &manifest)?;
            let image_id = reader
                .archives
                .get(&manifest.recovery_metadata.image_archive)
                .cloned();
            Ok(RestoreSource {
                repository_id: reader.id.clone(),
                archive_id: reader.archives[archive].clone(),
                image_id: image_id.clone(),
                point: RecoveryPoint {
                    archive: archive.to_owned(),
                    manifest,
                    image_retained: image_id.is_some(),
                },
                instance: serde_json::from_str(&instance)
                    .map_err(|e| format!("invalid structured recovery configuration: {e}"))?,
            })
        })
    }

    pub fn recovery_instance(&self, point: &RecoveryPoint) -> Result<serde_json::Value, String> {
        let source = self.restore_source(&point.archive)?;
        if source.point.manifest != point.manifest {
            return Err("archived manifest differs from the recovery point".into());
        }
        Ok(source.instance)
    }
    pub fn extract_recovery(&self, point: &RecoveryPoint, directory: &Path) -> Result<(), String> {
        self.verify_recovery_image(&point.manifest)?;
        self.extract_recovery_data(point, directory)
    }
    /// Authenticate the selection under Borg's extraction lock on both passes.
    pub(crate) fn extract_pinned(
        &self,
        point: &RecoveryPoint,
        repository_id: &str,
        archive_id: &str,
        directory: &Path,
        markers_only: bool,
    ) -> Result<(), String> {
        validate_manifest(&point.manifest, &point.archive)?;
        let target = self.target(&point.archive)?;
        let mut args = vec![
            "extract",
            "--expect-restore",
            repository_id,
            archive_id,
            "--numeric-ids",
            "--sparse",
            &target,
        ];
        let markers: Vec<_> = point
            .manifest
            .volumes
            .iter()
            .map(|v| format!("{}/.incus-service-volume", v.archive_path))
            .collect();
        if markers_only {
            empty_private_directory(directory)?;
            self.verify_archive(&point.archive, &point.manifest)?;
            self.run(&["check", "--verify-data", &target], None)?;
            args.extend(markers.iter().map(String::as_str));
        }
        self.run(&args, Some(directory))?;
        Ok(())
    }

    /// Verify/extract persistence when the caller independently validates a local
    /// exact image or an explicitly approved same-source replacement.
    pub fn extract_recovery_data(
        &self,
        point: &RecoveryPoint,
        directory: &Path,
    ) -> Result<(), String> {
        empty_private_directory(directory)?;
        validate_manifest(&point.manifest, &point.archive)?;
        self.verify_archive(&point.archive, &point.manifest)?;
        let target = self.target(&point.archive)?;
        self.run(&["check", "--verify-data", &target], None)?;
        self.run(
            &["extract", "--numeric-ids", "--sparse", &target],
            Some(directory),
        )?;
        Ok(())
    }
}
fn empty_private_directory(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !m.is_dir()
        || m.permissions().mode() & 0o077 != 0
        || fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .next()
            .is_some()
    {
        return Err("extraction requires an empty private directory".into());
    }
    Ok(())
}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn only_reuse_a_recent_full_check_of_the_same_encrypted_image() {
        let identity = ImageIdentity {
            repository: "a".repeat(64),
            name: image_archive(&"b".repeat(64)).unwrap(),
            archive: "c".repeat(64),
        };
        let mut receipt = VerifiedImage::fresh(identity.clone()).unwrap().receipt;
        let then = receipt.checked;
        let expires = then + 40 * 86400;
        assert!(receipt.matches(&identity, then));
        assert!(receipt.matches(&identity, expires - 1));
        assert!(!receipt.matches(&identity, expires));
        assert!(!receipt.matches(&identity, then - 1));
        let mut other = identity.clone();
        other.repository = "d".repeat(64);
        assert!(!receipt.matches(&other, then));
        other = identity.clone();
        other.archive = "d".repeat(64);
        assert!(!receipt.matches(&other, then));
        other = identity.clone();
        other.name = image_archive(&"d".repeat(64)).unwrap();
        assert!(!receipt.matches(&other, then));
        receipt.policy_version += 1;
        assert!(!receipt.matches(&identity, then));
        receipt.policy_version = ImageReceipt::VERSION;
        receipt.checked = 0;
        assert!(!receipt.matches(&identity, 1));
    }
}
