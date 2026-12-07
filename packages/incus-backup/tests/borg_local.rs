use incus_backup::archive::{BorgClient, Manifest, ManifestVolume};
use incus_backup::journal::{Journal, JournalStore, Phase, SnapshotIntent};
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
        "incus-backup-borg-test-{}-{nonce}-{}",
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
        recovery_point: "incus-backup-fixture-1".into(),
        snapshots: vec![
            SnapshotIntent {
                pool: "fast".into(),
                volume: "fixture-persist".into(),
                snapshot: "incus-backup-fixture-1".into(),
            },
            SnapshotIntent {
                pool: "fast".into(),
                volume: "fixture-persist-data".into(),
                snapshot: "incus-backup-fixture-1".into(),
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
    fs::write(stage.join("config/instance.yaml"), "name: fixture\n").unwrap();
    fs::write(stage.join("config/expanded.yaml"), "name: fixture\n").unwrap();
    fs::write(stage.join("config/volumes.json"), "{}\n").unwrap();
    fs::write(stage.join("volumes/persist/marker"), "primary-before\n").unwrap();
    fs::write(
        stage.join("volumes/persist-data/marker"),
        "secondary-before\n",
    )
    .unwrap();
    fs::write(stage.join("excluded-sentinel"), "must not appear\n").unwrap();
    let manifest = Manifest {
        recovery_metadata: None,
        schema_version: 1,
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
    let archive = client
        .archive_and_record(&store, &point, "testhost", &stage)
        .unwrap();
    assert_eq!(store.pending().unwrap()[0].phase, Phase::Archived);
    client.verify_data().unwrap();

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
            manifest.recovery_point = format!("incus-backup-123-{index}");
            fs::write(
                stage.join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            let name = format!("testhost--prod--{service}--incus-backup-123-{index}");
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
        "otherhost--prod--service--incus-backup-1",
        "testhost--test--service--incus-backup-1",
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
    client.prune("testhost", true).unwrap();
    let before = borg(&["list", "--short", repo], &root, None);
    assert_eq!(String::from_utf8(before.stdout).unwrap().lines().count(), 9);
    client.prune("testhost", false).unwrap();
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
    let forged = format!("{repo}::testhost--prod--wrong--incus-backup-forged");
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
