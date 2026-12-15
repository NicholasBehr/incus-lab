use backup_guests::archive::{BorgClient, Manifest, ManifestVolume, RecoveryMetadata};
use backup_guests::journal::{Journal, JournalStore, Phase, SnapshotIntent};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const PASSPHRASE: &str = "synthetic-only-local-borg-test-passphrase";
static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

fn root() -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "backup-guests-borg-test-{}-{nonce}-{}",
        std::process::id(),
        NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn borg(args: &[&str], root: &Path, directory: Option<&Path>) -> std::process::Output {
    let mut command = Command::new("borg");
    command
        .args(args)
        .env("BORG_PASSPHRASE", PASSPHRASE)
        .env("BORG_BASE_DIR", root.join("borg-state"));
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    command.output().expect("Borg executable available")
}

fn journal() -> Journal {
    Journal {
        schema_version: 1,
        project: "test".into(),
        instance: "fixture".into(),
        instance_kind: "container".into(),
        instance_id: "fixture-uuid".into(),
        original_status: "Running".into(),
        recovery_point: "backup-guests-fixture-1".into(),
        snapshots: vec![
            SnapshotIntent {
                pool: "fast".into(),
                volume: "fixture-persist".into(),
                snapshot: "backup-guests-fixture-1".into(),
            },
            SnapshotIntent {
                pool: "fast".into(),
                volume: "fixture-persist-data".into(),
                snapshot: "backup-guests-fixture-1".into(),
            },
        ],
        phase: Phase::Prepared,
    }
}

fn prepared_store(root: &Path) -> (JournalStore, Journal) {
    let store = JournalStore::open(root).unwrap();
    let mut point = journal();
    store.create(&point).unwrap();
    point.phase = Phase::Quiescing;
    store.advance(&point).unwrap();
    point.phase = Phase::Snapshotted;
    store.advance(&point).unwrap();
    point.phase = Phase::Resumed;
    store.advance(&point).unwrap();
    (store, point)
}

fn stage(root: &Path, point: &Journal) -> PathBuf {
    let stage = root.join("stage");
    fs::create_dir_all(stage.join("config")).unwrap();
    fs::create_dir_all(stage.join("volumes/persist")).unwrap();
    fs::create_dir_all(stage.join("volumes/persist-data")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        stage.join("config/instance.yaml"),
        "config: {}\ndevices: {}\nephemeral: false\nprofiles: [default]\n",
    )
    .unwrap();
    fs::write(
        stage.join("config/expanded.yaml"),
        "config: {}\ndevices: {}\n",
    )
    .unwrap();
    fs::write(stage.join("config/volumes.json"), "{}\n").unwrap();
    fs::write(stage.join("config/instance.json"), serde_json::to_vec(&serde_json::json!({
        "name":point.instance,"type":point.instance_kind,"profiles":["default"],"ephemeral":false,
        "config":{},"devices":{},"expanded_config":{},"expanded_devices":{}
    })).unwrap()).unwrap();
    fs::write(stage.join("volumes/persist/marker"), "primary-before\n").unwrap();
    fs::write(
        stage.join("volumes/persist-data/marker"),
        "secondary-before\n",
    )
    .unwrap();
    fs::write(stage.join("excluded-sentinel"), "must not appear\n").unwrap();
    let manifest = Manifest {
        recovery_metadata: RecoveryMetadata {
            capture_timestamp_unix: 123,
            configuration_revision: None,
            root_image: "2a5d328f92949dd3268a353b5812610f6d14ecde7ac3939353ca05616d25f2a9".into(),
            image_archive: backup_guests::recovery::image_archive(
                "2a5d328f92949dd3268a353b5812610f6d14ecde7ac3939353ca05616d25f2a9",
            )
            .unwrap(),
            image_properties: Default::default(),
            ownership_mapping: Default::default(),
            persistence_devices: Default::default(),
            external_dependencies: Default::default(),
            volume_properties: Default::default(),
        },
        schema_version: 2,
        host: "testhost".into(),
        project: point.project.clone(),
        instance: point.instance.clone(),
        instance_type: point.instance_kind.clone(),
        recovery_point: point.recovery_point.clone(),
        original_status: point.original_status.clone(),
        consistency: "clean-shutdown".into(),
        root_included: false,
        volumes: point
            .snapshots
            .iter()
            .map(|volume| {
                let primary = volume.volume == "fixture-persist";
                ManifestVolume {
                    pool: volume.pool.clone(),
                    source: volume.volume.clone(),
                    mount: if primary { "/persist" } else { "/persist-data" }.into(),
                    dataset: format!("fast/custom/{}", volume.volume),
                    snapshot: volume.snapshot.clone(),
                    snapshot_guid: if primary { "123" } else { "456" }.into(),
                    archive_path: if primary {
                        "volumes/persist"
                    } else {
                        "volumes/persist-data"
                    }
                    .into(),
                }
            })
            .collect(),
    };
    fs::write(
        stage.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    stage
}

#[test]
fn encrypted_archive_restores_only_declared_volumes_and_replays_after_commit() {
    let root = root();
    fs::create_dir(&root).unwrap();
    let repository = root.join("repo");
    let repository_string = repository.to_str().unwrap();
    assert!(borg(
        &["init", "--encryption=repokey", repository_string],
        &root,
        None
    )
    .status
    .success());
    let (store, point) = prepared_store(&root.join("journal"));
    let stage = stage(&root, &point);
    let client = BorgClient::new(repository_string)
        .unwrap()
        .with_environment("BORG_PASSPHRASE", PASSPHRASE)
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap());
    let image = root.join("image");
    fs::create_dir(&image).unwrap();
    fs::write(image.join("image"), b"synthetic immutable image").unwrap();
    client
        .retain_exported_image(
            &image,
            &backup_guests::recovery::ImageRecord {
                schema_version: 1,
                fingerprint: "2a5d328f92949dd3268a353b5812610f6d14ecde7ac3939353ca05616d25f2a9"
                    .into(),
                instance_type: "container".into(),
                properties: Default::default(),
                files: vec!["image".into()],
            },
        )
        .unwrap();
    let archive = client
        .archive_and_record(&store, &point, "testhost", &stage)
        .unwrap();
    assert_eq!(store.pending().unwrap()[0].phase, Phase::Archived);
    client.verify_data().unwrap();
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(stage.join("manifest.json")).unwrap()).unwrap();
    let instance = client
        .recovery_instance(&backup_guests::recovery::RecoveryPoint {
            archive: archive.clone(),
            manifest,
            image_retained: false,
        })
        .unwrap();
    assert_eq!(instance["name"], "fixture");
    assert_eq!(instance["type"], "container");
    assert_eq!(instance["profiles"], serde_json::json!(["default"]));
    assert_eq!(instance["ephemeral"], false);

    let restored = root.join("restored");
    fs::create_dir(&restored).unwrap();
    let target = format!("{repository_string}::{archive}");
    assert!(borg(&["extract", &target], &root, Some(&restored))
        .status
        .success());
    assert_eq!(
        fs::read_to_string(restored.join("volumes/persist/marker")).unwrap(),
        "primary-before\n"
    );
    assert_eq!(
        fs::read_to_string(restored.join("volumes/persist-data/marker")).unwrap(),
        "secondary-before\n"
    );
    assert!(!restored.join("excluded-sentinel").exists());

    // Simulate a crash after Borg committed but before the journal advanced.
    let (replay_store, replay_point) = prepared_store(&root.join("replay-journal"));
    assert_eq!(
        client
            .archive_and_record(&replay_store, &replay_point, "testhost", &stage)
            .unwrap(),
        archive
    );
    assert_eq!(replay_store.pending().unwrap()[0].phase, Phase::Archived);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unencrypted_repository_is_rejected_before_archive_creation() {
    let root = root();
    fs::create_dir(&root).unwrap();
    let repository = root.join("repo");
    let repository_string = repository.to_str().unwrap();
    assert!(borg(
        &["init", "--encryption=none", repository_string],
        &root,
        None
    )
    .status
    .success());
    let (store, point) = prepared_store(&root.join("journal"));
    let stage = stage(&root, &point);
    let client = BorgClient::new(repository_string)
        .unwrap()
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap());
    assert!(client
        .archive_and_record(&store, &point, "testhost", &stage)
        .is_err());
    assert!(client.verify_data().is_err());
    assert_eq!(store.pending().unwrap()[0].phase, Phase::Resumed);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn retention_discovers_deleted_services_and_preserves_other_namespaces() {
    let root = root();
    fs::create_dir(&root).unwrap();
    let repo = root.join("repo");
    let repo = repo.to_str().unwrap();
    assert!(borg(&["init", "--encryption=repokey", repo], &root, None)
        .status
        .success());
    let mut point = journal();
    point.project = "prod".into();
    let stage = stage(&root, &point);
    let mut expected = Vec::new();
    for service in ["deleted-service", "deleted-service-extra"] {
        for index in 1..=3 {
            let mut manifest: Manifest =
                serde_json::from_slice(&fs::read(stage.join("manifest.json")).unwrap()).unwrap();
            manifest.instance = service.into();
            for volume in &mut manifest.volumes {
                volume.source = format!("{service}-{}", volume.mount.trim_start_matches('/'));
            }
            manifest.recovery_point = format!("backup-guests-123-{index}");
            for volume in &mut manifest.volumes {
                volume.snapshot = manifest.recovery_point.clone();
            }
            fs::write(
                stage.join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            let name = format!("testhost--prod--{service}--backup-guests-123-{index}");
            let target = format!("{repo}::{name}");
            let timestamp = format!("2020-01-01T00:00:0{index}");
            assert!(borg(
                &[
                    "create",
                    "--timestamp",
                    &timestamp,
                    &target,
                    "manifest.json"
                ],
                &root,
                Some(&stage)
            )
            .status
            .success());
            if index == 1 || index == 3 {
                expected.push(name);
            }
        }
    }
    for name in [
        "unrelated",
        "otherhost--prod--service--backup-guests-1",
        "testhost--test--service--backup-guests-1",
    ] {
        assert!(borg(
            &["create", &format!("{repo}::{name}"), "manifest.json"],
            &root,
            Some(&stage)
        )
        .status
        .success());
        expected.push(name.into());
    }
    let client = BorgClient::new(repo)
        .unwrap()
        .with_environment("BORG_PASSPHRASE", PASSPHRASE)
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap());
    let preview = client.prune("testhost", true).unwrap();
    let mut preview_names: Vec<_> = preview
        .retained
        .iter()
        .map(|m| {
            format!(
                "{}--{}--{}--{}",
                m.host, m.project, m.instance, m.recovery_point
            )
        })
        .collect();
    preview_names.sort();
    let before = borg(&["list", "--short", repo], &root, None);
    assert_eq!(String::from_utf8(before.stdout).unwrap().lines().count(), 9);
    let committed = client.prune("testhost", false).unwrap();
    let mut committed_names: Vec<_> = committed
        .retained
        .iter()
        .map(|m| {
            format!(
                "{}--{}--{}--{}",
                m.host, m.project, m.instance, m.recovery_point
            )
        })
        .collect();
    committed_names.sort();
    assert_eq!(committed_names, preview_names);
    assert_eq!(committed_names.len(), 4);
    client.compact().unwrap();
    let after = borg(&["list", "--short", repo], &root, None);
    let mut actual: Vec<_> = String::from_utf8(after.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    client.verify_data().unwrap();
    // A forged name must fail the entire preflight before touching any series.
    let forged = format!("{repo}::testhost--prod--wrong--backup-guests-forged");
    assert!(
        borg(&["create", &forged, "manifest.json"], &root, Some(&stage))
            .status
            .success()
    );
    let before = borg(&["list", "--short", repo], &root, None).stdout;
    assert!(client.prune("testhost", false).is_err());
    assert_eq!(borg(&["list", "--short", repo], &root, None).stdout, before);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn retained_image_is_shared_verified_and_required_for_recovery() {
    use backup_guests::recovery::{check_image_files, ImageRecord};
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    let root = root();
    fs::create_dir(&root).unwrap();
    let repo = root.join("repo");
    let repo = repo.to_str().unwrap();
    assert!(borg(&["init", "--encryption=repokey", repo], &root, None)
        .status
        .success());
    let image = root.join("image");
    fs::create_dir(&image).unwrap();
    let metadata = b"synthetic image metadata";
    let payload = b"synthetic root filesystem";
    fs::write(image.join("image.tar.xz"), metadata).unwrap();
    fs::write(image.join("image.rootfs"), payload).unwrap();
    let mut hash = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = hash.stdin.take().unwrap();
        input.write_all(metadata).unwrap();
        input.write_all(payload).unwrap();
    }
    let fingerprint = String::from_utf8(hash.wait_with_output().unwrap().stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    let record = ImageRecord {
        schema_version: 1,
        fingerprint: fingerprint.clone(),
        instance_type: "container".into(),
        properties: BTreeMap::new(),
        files: vec!["image.tar.xz".into(), "image.rootfs".into()],
    };
    let client = BorgClient::new(repo)
        .unwrap()
        .with_environment("BORG_PASSPHRASE", PASSPHRASE)
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap());
    let reference = client.retain_exported_image(&image, &record).unwrap();
    assert_eq!(
        client.retain_exported_image(&image, &record).unwrap(),
        reference
    );
    let mut point = journal();
    point.project = "prod".into();
    let store = JournalStore::open(&root.join("journals")).unwrap();
    store.create(&point).unwrap();
    point.phase = Phase::Quiescing;
    store.advance(&point).unwrap();
    point.phase = Phase::Snapshotted;
    store.advance(&point).unwrap();
    point.phase = Phase::Resumed;
    store.advance(&point).unwrap();
    let stage = stage(&root, &point);
    let mut manifest: Manifest =
        serde_json::from_slice(&fs::read(stage.join("manifest.json")).unwrap()).unwrap();
    manifest.recovery_metadata = RecoveryMetadata {
        capture_timestamp_unix: 123,
        configuration_revision: Some("a".repeat(40)),
        root_image: fingerprint.clone(),
        image_archive: reference.clone(),
        image_properties: BTreeMap::new(),
        ownership_mapping: BTreeMap::new(),
        persistence_devices: BTreeMap::new(),
        external_dependencies: BTreeMap::new(),
        volume_properties: BTreeMap::new(),
    };
    fs::write(
        stage.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let archive = client
        .archive_and_record(&store, &point, "testhost", &stage)
        .unwrap();
    // Incomplete Borg checkpoints must not hide the completed recovery point.
    assert!(borg(
        &[
            "create",
            &format!("{repo}::{archive}.checkpoint"),
            "manifest.json"
        ],
        &root,
        Some(&stage)
    )
    .status
    .success());
    let catalog = client.recovery_catalog().unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].archive, archive);
    assert!(catalog[0].image_retained);
    assert_eq!(
        catalog[0].manifest.recovery_metadata.image_archive,
        reference
    );
    let mut invalid = catalog[0].manifest.clone();
    invalid.schema_version = 1;
    assert!(backup_guests::recovery::validate_manifest(&invalid, &archive).is_err());
    invalid = catalog[0].manifest.clone();
    invalid.recovery_metadata.image_archive = "unrelated-image".into();
    assert!(backup_guests::recovery::validate_manifest(&invalid, &archive).is_err());
    let extracted = root.join("extracted");
    fs::create_dir(&extracted).unwrap();
    fs::set_permissions(&extracted, fs::Permissions::from_mode(0o700)).unwrap();
    client.extract_recovery(&catalog[0], &extracted).unwrap();
    assert!(extracted.join("volumes/persist/marker").is_file());
    assert!(!extracted.join("image.tar.xz").exists());
    let restored_image = root.join("restored-image");
    fs::create_dir(&restored_image).unwrap();
    fs::set_permissions(&restored_image, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        client.extract_image(&fingerprint, &restored_image).unwrap(),
        record
    );
    assert_eq!(
        fs::read(restored_image.join("image.rootfs")).unwrap(),
        payload
    );
    client.prune("testhost", false).unwrap();
    assert_eq!(client.retained_image(&fingerprint).unwrap(), record);
    fs::write(image.join("image.rootfs"), "corrupt").unwrap();
    assert!(check_image_files(&image, &record).is_err());
    assert!(client.retain_exported_image(&image, &record).is_err());
    assert!(
        borg(&["delete", &format!("{repo}::{reference}")], &root, None)
            .status
            .success()
    );
    assert!(!client.recovery_catalog().unwrap()[0].image_retained);
    assert!(client.verify_recovery_image(&catalog[0].manifest).is_err());
    let local_image_recovery = root.join("local-image-recovery");
    fs::create_dir(&local_image_recovery).unwrap();
    fs::set_permissions(&local_image_recovery, fs::Permissions::from_mode(0o700)).unwrap();
    client
        .extract_recovery_data(&catalog[0], &local_image_recovery)
        .unwrap();
    assert!(local_image_recovery
        .join("volumes/persist/marker")
        .is_file());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_refuses_symlinked_configuration_before_extracting() {
    use backup_guests::recovery::RecoveryPoint;
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = root();
    fs::create_dir(&root).unwrap();
    let repo = root.join("repo");
    let repo = repo.to_str().unwrap();
    assert!(borg(&["init", "--encryption=repokey", repo], &root, None)
        .status
        .success());
    let point = journal();
    let stage = stage(&root, &point);
    fs::remove_file(stage.join("config/instance.json")).unwrap();
    symlink("/etc/passwd", stage.join("config/instance.json")).unwrap();
    let archive = "testhost--test--fixture--backup-guests-fixture-1";
    assert!(borg(
        &[
            "create",
            &format!("{repo}::{archive}"),
            "manifest.json",
            "config",
            "volumes/persist",
            "volumes/persist-data"
        ],
        &root,
        Some(&stage)
    )
    .status
    .success());
    let manifest = serde_json::from_slice(&fs::read(stage.join("manifest.json")).unwrap()).unwrap();
    let client = BorgClient::new(repo)
        .unwrap()
        .with_environment("BORG_PASSPHRASE", PASSPHRASE)
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap());
    let destination = root.join("destination");
    fs::create_dir(&destination).unwrap();
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o700)).unwrap();
    let result = client.extract_recovery_data(
        &RecoveryPoint {
            archive: archive.into(),
            manifest,
            image_retained: false,
        },
        &destination,
    );
    assert!(result.unwrap_err().contains("configuration"));
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
    fs::remove_dir_all(root).unwrap();
}
