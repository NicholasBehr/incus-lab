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
        binding: None,
        window: None,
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
        binding: None,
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
    let mut verified = Default::default();
    let (archive, _) = client
        .archive_in_run(&store, &point, "testhost", &stage, &mut verified)
        .unwrap();
    assert_eq!(store.pending().unwrap()[0].phase, Phase::Archived);
    client.verify_data().unwrap();
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(stage.join("manifest.json")).unwrap()).unwrap();
    let image_name = manifest.recovery_metadata.image_archive.clone();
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
            .unwrap()
            .0,
        archive
    );
    assert_eq!(replay_store.pending().unwrap()[0].phase, Phase::Archived);

    // A replacement with the same name must not inherit the first readback.
    let image_target = format!("{repository_string}::{}", image_name);
    assert!(borg(&["delete", &image_target], &root, None)
        .status
        .success());
    fs::write(image.join("unexpected"), "extra").unwrap();
    assert!(borg(
        &["create", &image_target, "image.json", "image", "unexpected"],
        &root,
        Some(&image)
    )
    .status
    .success());
    let (changed, pending) = prepared_store(&root.join("changed-journal"));
    let error = client
        .archive_in_run(&changed, &pending, "testhost", &stage, &mut verified)
        .unwrap_err();
    if option_env!("BORG_CREATE_HELPER").is_some() {
        assert!(
            error.contains("Root image changed before backup"),
            "{error}"
        );
        let error = client
            .archive_and_record(&changed, &pending, "testhost", &stage)
            .unwrap_err();
        assert!(error.contains("unsafe image archive contents"), "{error}");
    } else {
        assert!(error.contains("unsafe image archive contents"), "{error}");
    }
    assert_eq!(changed.pending().unwrap()[0].phase, Phase::Resumed);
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
fn checked_prune_refuses_inventory_drift_and_deletes_only_the_approved_point() {
    if option_env!("BORG_REMOVE_HELPER").is_none() {
        return;
    }
    let root = root();
    fs::create_dir(&root).unwrap();
    let directory = root.join("repo");
    let repo = directory.to_str().unwrap();
    assert!(borg(&["init", "--encryption=repokey", repo], &root, None)
        .status
        .success());
    let client = BorgClient::new(repo)
        .unwrap()
        .with_environment("BORG_PASSPHRASE", PASSPHRASE)
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap());
    let id = client.repository_inventory(true).unwrap().0;
    let mut point = journal();
    point.project = "prod".into();
    for n in 1..=2 {
        point.recovery_point = format!("backup-guests-123-{n}");
        for volume in &mut point.snapshots {
            volume.snapshot = point.recovery_point.clone();
        }
        let stage = stage(&root, &point);
        let file = stage.join("manifest.json");
        let mut manifest: Manifest = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        manifest.recovery_metadata.configuration_revision = Some("d".repeat(40));
        manifest.binding = Some(Box::new(backup_guests::journal::BackupIdentity {
            service_id: "a".repeat(32),
            repository_id: id.clone(),
            revision: "d".repeat(40),
            image: manifest.recovery_metadata.root_image.clone(),
        }));
        fs::write(file, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let target = format!("{repo}::testhost--prod--fixture--{}", point.recovery_point);
        assert!(borg(
            &[
                "create",
                "--timestamp",
                &format!("2025-01-0{n}T12:00:00"),
                &target,
                "manifest.json"
            ],
            &root,
            Some(&stage)
        )
        .status
        .success());
    }
    let client = client
        .pinned(&id)
        .with_retention(backup_guests::policy::Retention {
            last: 1,
            ..Default::default()
        });
    let preview = client.prune("testhost", Some("fixture"), true).unwrap();
    assert_eq!(preview.removals().len(), 1);
    let proof = client.check_retention(preview.clone(), |_| {}).unwrap();
    assert!(borg(
        &["create", &format!("{repo}::unrelated"), "manifest.json"],
        &root,
        Some(&root.join("stage"))
    )
    .status
    .success());
    assert!(client
        .apply_checked("testhost", "fixture", &preview, proof)
        .is_err());
    assert_eq!(client.repository_inventory(true).unwrap().1.len(), 3);
    let current = client.prune("testhost", Some("fixture"), true).unwrap();
    let proof = client.check_retention(current.clone(), |_| {}).unwrap();
    client
        .apply_checked("testhost", "fixture", &current, proof)
        .unwrap();
    let inventory = client.repository_inventory(true).unwrap().1;
    assert_eq!(inventory.len(), 2);
    assert!(inventory.contains_key("unrelated"));
    assert!(inventory.contains_key("testhost--prod--fixture--backup-guests-123-2"));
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
    // The second series has 15 distinct months. Its oldest point is in a
    // separate year, so either a yearly tier or a fourth monthly slot keeps it.
    for (service, monthly) in [("deleted-service", false), ("deleted-service--extra", true)] {
        for index in 1..=if monthly { 15 } else { 3 } {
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
            let timestamp = if monthly {
                let month = 11 + index - 1;
                format!("{}-{:02}-15T12:00:00", 2019 + month / 12, month % 12 + 1)
            } else {
                format!("2020-01-01T00:00:0{index}")
            };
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
            if (monthly && index > 1) || (!monthly && index != 2) {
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
    let scoped = client
        .prune("testhost", Some("deleted-service"), true)
        .unwrap();
    assert_eq!(scoped.retained.len(), 2);
    assert!(scoped
        .retained
        .iter()
        .all(|m| m.instance == "deleted-service"));
    // A successful fleet check can authorize only that exact plan. Exercise
    // the same mismatch path used if retention changes while another job runs.
    let pinned = BorgClient::new(repo)
        .unwrap()
        .with_environment("BORG_PASSPHRASE", PASSPHRASE)
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap())
        .pinned(&client.repository_inventory(true).unwrap().0);
    let proof = pinned.check_retention(scoped.clone(), |_| {}).unwrap();
    let mut changed = scoped.clone();
    changed.retained.clear();
    assert!(pinned
        .apply_checked("testhost", "deleted-service", &changed, proof)
        .is_err_and(|e| e.contains("decisions changed")));
    assert!(client.apply_retention("testhost", None, &scoped).is_err());
    let committed = client
        .apply_retention("testhost", Some("deleted-service"), &scoped)
        .unwrap();
    assert_eq!(committed.retained, scoped.retained);
    let names = String::from_utf8(borg(&["list", "--short", repo], &root, None).stdout).unwrap();
    assert_eq!(
        names
            .lines()
            .filter(|n| n.starts_with("testhost--prod--deleted-service--extra--"))
            .count(),
        15
    );
    assert!(!names
        .lines()
        .any(|n| n == "testhost--prod--deleted-service--backup-guests-123-2"));
    let preview = client.prune("testhost", None, true).unwrap();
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
    assert_eq!(
        String::from_utf8(before.stdout).unwrap().lines().count(),
        20
    );
    let committed = client.apply_retention("testhost", None, &preview).unwrap();
    assert!(client.apply_retention("testhost", None, &preview).is_err());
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
    assert_eq!(committed_names.len(), 16);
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
    assert!(client.prune("testhost", None, false).is_err());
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
    let (archive, _) = client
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
    // A test service can contain the production delimiter in its name. The
    // catalog must use the manifest's project rather than substring membership.
    let mut test_manifest = catalog[0].manifest.clone();
    test_manifest.project = "test".into();
    test_manifest.instance = "fixture--prod--extra".into();
    for volume in &mut test_manifest.volumes {
        volume.source = format!(
            "{}-{}",
            test_manifest.instance,
            volume.mount.trim_start_matches('/')
        );
    }
    fs::write(
        stage.join("manifest.json"),
        serde_json::to_vec(&test_manifest).unwrap(),
    )
    .unwrap();
    let test_archive = format!(
        "{repo}::testhost--test--fixture--prod--extra--{}",
        test_manifest.recovery_point
    );
    assert!(borg(
        &["create", &test_archive, "manifest.json"],
        &root,
        Some(&stage)
    )
    .status
    .success());
    fs::write(
        stage.join("manifest.json"),
        serde_json::to_vec(&catalog[0].manifest).unwrap(),
    )
    .unwrap();
    assert_eq!(client.recovery_catalog().unwrap().len(), 1);
    assert!(client.history(Some("extra"), false).unwrap().is_empty());
    assert!(client.history(Some("fixt"), false).unwrap().is_empty());
    let history = client.history(Some("fixture"), true).unwrap();
    assert_eq!(history, vec![(catalog[0].clone(), Ok(()))]);
    assert_eq!(client.history(Some("fixture"), false).unwrap(), history);
    assert_eq!(catalog[0].archive, archive);
    client.verify_recovery_point(&catalog[0]).unwrap();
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
    client.prune("testhost", None, false).unwrap();
    assert_eq!(client.retained_image(&fingerprint).unwrap(), record);
    let check_cached_image = |helper: &str| {
        let mut child = Command::new(helper)
            .env("BORG_PASSPHRASE", PASSPHRASE)
            .env("BORG_BASE_DIR", root.join("borg-state"))
            .args(["list", repo])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let request =
            serde_json::json!([archive, "manifest.json", true, true, [archive, reference]]);
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        child.wait_with_output().unwrap()
    };
    if let Some(helper) = option_env!("BORG_READ_HELPER") {
        let checked = check_cached_image(helper);
        assert!(
            checked.status.success(),
            "{}",
            String::from_utf8_lossy(&checked.stderr)
        );
    }
    fs::write(image.join("image.rootfs"), "corrupt").unwrap();
    assert!(check_image_files(&image, &record).is_err());
    assert!(client.retain_exported_image(&image, &record).is_err());
    assert!(
        borg(&["delete", &format!("{repo}::{reference}")], &root, None)
            .status
            .success()
    );
    assert!(!client.recovery_catalog().unwrap()[0].image_retained);
    assert!(client.history(None, false).unwrap()[0].1.is_err());
    assert!(client.verify_recovery_image(&catalog[0].manifest).is_err());
    if let Some(helper) = option_env!("BORG_READ_HELPER") {
        assert!(!check_cached_image(helper).status.success());
        // A new Borg archive can be internally authentic while its bytes no
        // longer match the Incus fingerprint in the original image record.
        let target = format!("{repo}::{reference}");
        assert!(borg(
            &[
                "create",
                &target,
                "image.json",
                "image.tar.xz",
                "image.rootfs"
            ],
            &root,
            Some(&image)
        )
        .status
        .success());
        assert!(client.verify_recovery_image(&catalog[0].manifest).is_err());
        assert!(borg(&["delete", &target], &root, None).status.success());
    }
    let local_image_recovery = root.join("local-image-recovery");
    fs::create_dir(&local_image_recovery).unwrap();
    fs::set_permissions(&local_image_recovery, fs::Permissions::from_mode(0o700)).unwrap();
    client
        .extract_recovery_data(&catalog[0], &local_image_recovery)
        .unwrap();
    assert!(local_image_recovery
        .join("volumes/persist/marker")
        .is_file());

    if option_env!("BORG_CREATE_HELPER").is_some() {
        // Recreating an archive can copy its comment verbatim. Keep the
        // original chunk reachable via the checkpoint, but change the file.
        let target = format!("{repo}::{archive}");
        let info = borg(&["info", "--json", &target], &root, None);
        let info: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
        let comment = info["archives"][0]["comment"].as_str().unwrap();
        assert!(comment.starts_with("backup-guests:manifest:1:"));
        assert!(borg(&["delete", &target], &root, None).status.success());
        manifest.recovery_metadata.capture_timestamp_unix += 1;
        fs::write(
            stage.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(borg(
            &["create", "--comment", comment, &target, "manifest.json"],
            &root,
            Some(&stage)
        )
        .status
        .success());
        assert_eq!(client.history(None, false).unwrap()[0].0.manifest, manifest);
    }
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

#[test]
fn removal_is_exact_append_only_and_checks_approval_under_native_borg_lock() {
    use backup_guests::recovery::ImageRecord;
    use backup_guests::removal::Removal;
    use std::collections::BTreeMap;
    use std::process::Stdio;
    let root = root();
    fs::create_dir(&root).unwrap();
    let repository = root.join("repo");
    let repo = repository.to_str().unwrap();
    assert!(borg(
        &["init", "--encryption=repokey", "--append-only", repo],
        &root,
        None
    )
    .status
    .success());
    let client = BorgClient::new(repo)
        .unwrap()
        .with_environment("BORG_PASSPHRASE", PASSPHRASE)
        .with_environment("BORG_BASE_DIR", root.join("borg-state").to_str().unwrap());
    let image = |label: &str| {
        let directory = root.join(label);
        fs::create_dir(&directory).unwrap();
        let path = directory.join("image.tar.xz");
        fs::write(&path, label).unwrap();
        let hash = Command::new("sha256sum").arg(path).output().unwrap();
        let fingerprint = String::from_utf8(hash.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        client
            .retain_exported_image(
                &directory,
                &ImageRecord {
                    schema_version: 1,
                    fingerprint: fingerprint.clone(),
                    instance_type: "container".into(),
                    properties: BTreeMap::new(),
                    files: vec!["image.tar.xz".into()],
                },
            )
            .unwrap();
        fingerprint
    };
    let shared = image("shared");
    let exclusive = image("exclusive");
    let stage = stage(&root, &journal());
    let original: Manifest =
        serde_json::from_slice(&fs::read(stage.join("manifest.json")).unwrap()).unwrap();
    let add = |host: &str, project: &str, name: &str, point: &str, image: &str| {
        let mut manifest = original.clone();
        manifest.host = host.into();
        manifest.project = project.into();
        manifest.instance = name.into();
        manifest.recovery_point = format!("backup-guests-{point}");
        manifest.recovery_metadata.root_image = image.into();
        manifest.recovery_metadata.image_archive =
            backup_guests::recovery::image_archive(image).unwrap();
        for volume in &mut manifest.volumes {
            volume.source = format!("{name}-{}", volume.mount.trim_start_matches('/'));
            volume.snapshot = manifest.recovery_point.clone();
        }
        let archive = format!("{host}--{project}--{name}--{}", manifest.recovery_point);
        fs::write(
            stage.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(borg(
            &["create", &format!("{repo}::{archive}"), "manifest.json"],
            &root,
            Some(&stage)
        )
        .status
        .success());
        archive
    };
    let first = add("testhost", "prod", "fixture", "first", &shared);
    let second = add("testhost", "prod", "fixture", "second", &exclusive);
    let other = add("testhost", "prod", "fixture-other", "other", &shared);
    let foreign = add("otherhost", "prod", "fixture", "foreign", &shared);
    let test = add("testhost", "test", "fixture", "test", &shared);
    let unknown = format!("{repo}::testhost--default--fixture--backup-guests-forged");
    assert!(
        borg(&["create", &unknown, "manifest.json"], &root, Some(&stage))
            .status
            .success()
    );
    let before = borg(&["list", "--short", repo], &root, None).stdout;
    assert!(client.plan_removal("testhost", "prod", "fixture").is_err());
    assert_eq!(borg(&["list", "--short", repo], &root, None).stdout, before);
    assert!(borg(&["delete", &unknown], &root, None).status.success());
    let checkpoint = format!("{repo}::{first}.checkpoint");
    assert!(borg(
        &["create", &checkpoint, "manifest.json"],
        &root,
        Some(&stage)
    )
    .status
    .success());
    assert!(client.plan_removal("testhost", "prod", "fixture").is_err());
    assert!(borg(&["delete", &checkpoint], &root, None).status.success());
    assert!(client.plan_removal("testhost", "test", "fixture").is_err());
    assert!(client.plan_removal("testhost", "prod", "missing").is_err());
    let approved = client.plan_removal("testhost", "prod", "fixture").unwrap();
    assert_eq!(approved.points.len(), 2);
    assert_eq!(approved.images.len(), 1);
    // A new reference added after approval must be caught inside the delete
    // transaction itself, not only by the Rust preflight.
    let new_owner = add("otherhost", "prod", "new-owner", "new", &exclusive);
    let guard = std::env::var("BORG_REMOVE_HELPER")
        .expect("run Borg adapter integration through the Nix check");
    let mut child = Command::new(guard)
        .arg("delete")
        .arg(repo)
        .args(approved.points.keys())
        .args(&approved.images)
        .env("BORG_PASSPHRASE", PASSPHRASE)
        .env("BORG_BASE_DIR", root.join("borg-state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &approved).unwrap();
    let denied = child.wait_with_output().unwrap();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("changed after approval"));
    assert!(client.remove_archives(&approved).is_err());
    let current = client.plan_removal("testhost", "prod", "fixture").unwrap();
    assert!(current.images.is_empty());
    let mut segments = Vec::new();
    for directory in fs::read_dir(repository.join("data")).unwrap() {
        for file in fs::read_dir(directory.unwrap().path()).unwrap() {
            let path = file.unwrap().path();
            segments.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    client.remove_archives(&current).unwrap();
    let listing = String::from_utf8(borg(&["list", "--short", repo], &root, None).stdout).unwrap();
    assert!(!listing.lines().any(|name| name == first || name == second));
    for name in [&other, &foreign, &test, &new_owner] {
        assert!(listing.lines().any(|line| line == name));
    }
    for (path, bytes) in segments {
        assert_eq!(
            fs::read(path).unwrap(),
            bytes,
            "append-only removal rewrote committed data"
        );
    }
    let last_reference: Removal = client
        .plan_removal("otherhost", "prod", "new-owner")
        .unwrap();
    assert_eq!(last_reference.images.len(), 1);
    client.remove_archives(&last_reference).unwrap();
    assert!(client.retained_image(&exclusive).is_err());
    assert!(client.retained_image(&shared).is_ok());
    client.verify_data().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn snapshot_comparison_and_pinned_extraction_use_authenticated_archive() {
    use std::io::Write;
    use std::process::Stdio;
    let Some(helper) = option_env!("BORG_READ_HELPER") else {
        return;
    };
    let root = root();
    fs::create_dir(&root).unwrap();
    let dir = stage(&root, &journal());
    let repo = root.join("repo");
    let repo = repo.to_str().unwrap();
    let target = format!("{repo}::capture");
    assert!(
        borg(&["init", "--encryption=repokey-blake2", repo], &root, None)
            .status
            .success()
    );
    assert!(borg(
        &[
            "create",
            "--numeric-ids",
            &target,
            "manifest.json",
            "volumes"
        ],
        &root,
        Some(&dir)
    )
    .status
    .success());
    let command = || {
        let mut cmd = Command::new(helper);
        cmd.env("BORG_PASSPHRASE", PASSPHRASE)
            .env("BORG_BASE_DIR", root.join("borg-state"));
        cmd
    };
    let compare = |reuse: bool| {
        let mut child = command()
            .args(["list", "--json", repo])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let request = serde_json::json!([
            "capture",
            "manifest.json",
            true,
            reuse,
            reuse.then_some("capture"),
            dir,
            reuse
        ]);
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        child.wait_with_output().unwrap()
    };
    let checked = compare(false);
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let reused = compare(true);
    assert!(
        reused.status.success()
            && String::from_utf8_lossy(&reused.stderr).contains("hashed 0 bytes, reused 32 bytes"),
        "{}",
        String::from_utf8_lossy(&reused.stderr)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8(checked.stdout)
        .unwrap()
        .lines()
        .take(2)
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let repo_id = lines[0][0]["repository"]["id"].as_str().unwrap();
    let id = lines[1][0]["id"].as_str().unwrap();
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    let extract = |id: &str| {
        command()
            .args([
                "extract",
                "--expect-restore",
                repo_id,
                id,
                "--numeric-ids",
                "--sparse",
                &target,
                "volumes/persist/marker",
            ])
            .current_dir(&out)
            .output()
            .unwrap()
    };
    assert!(!extract(&"0".repeat(64)).status.success());
    assert!(fs::read_dir(&out).unwrap().next().is_none());
    let result = extract(id);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read(out.join("volumes/persist/marker")).unwrap(),
        b"primary-before\n"
    );
    fs::write(dir.join("volumes/persist/marker"), b"different-data\n").unwrap();
    assert!(!compare(false).status.success());
    assert!(!compare(true).status.success());
    fs::remove_dir_all(root).unwrap();
}
