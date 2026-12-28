# Shared media storage

The library has its own lifecycle. One independent Incus ZFS filesystem
custom volume on `bulk` supplies a single mount at `/data` to each participating
container. This keeps staging, publication and library imports on one filesystem.
Separate mounts of sibling directories can break hardlinks and rename.

The production volume is `bulk/library`. Use a distinct test volume in `test`.
Never make this disk dependent on an instance, attach it under persistence,
or replace it during a root rotation. The first version supports containers
with matching UID maps. It rejects VMs and unknown projects and roles.

## Ownership and permissions

| Role | UID and primary GID | Additional GIDs | Allowed paths |
| --- | --- | --- | --- |
| sync | 1904 | 1901, 1902 | Write `.incoming` and both torrent categories |
| radarr | 1901 | none | Write `torrents/movies` and `media/movies` |
| sonarr | 1902 | none | Write `torrents/tv` and `media/tv` |
| reader | 1905 | none | Read both library categories on a read-only disk |

The [initializer](../packages/media-storage/src/main.rs) defines the exact
directory modes. Root owns the common parents. Category directories use
setgid so new library subdirectories inherit the reader group. The managers
run with umask 0027. Keep their library directories group readable and
traversable. Avoid recursive permission changes after import.

These permissions isolate unprivileged applications. A root process in
a writable container can bypass them. Use trusted guests, reserve these IDs,
drop application capabilities and keep other workloads off this mount.
The reader's read-only mount also blocks writes from guest root.

## Provisioning and startup

The [Nix helper](../lib/media-storage.nix) produces an external device,
NixOS accounts and systemd settings. For example, a future Radarr guest
can use the following declarations, with the flake library supplied as
`lab` and the actual project selected by the deployment.

```nix
let
  storage = lab.mkMediaStorage {
    project = "test";
    source = "mc-library";
    type = "container";
    role = "radarr";
  };
in
{
  users = storage.accounts;
  systemd.services.radarr.serviceConfig = storage.serviceConfig;
}
```

Use `storage.devices.data` alongside the service's private disks. Keep
`/persist` exclusive for each application's configuration, credentials,
database and identity. In production omit `source` and use `project = "prod"`.
Ensure all service processes use the declared identity. Run the guard before
any application initialization that touches the library.

1. Under the host lifecycle lock, verify the project, pool, custom filesystem
   type, volume name, expanded devices, UID maps and authorized attachments.
   Create a new empty volume once. Never initialize an existing library.
2. Attach it writable to a single trusted setup container with the
   `media-storage` package. Run `media-storage init test mc-library` in the
   lab or `media-storage init prod library` for a new production volume.
   Initialization requires exclusive setup access. It creates the marker
   last. Repeating it validates the marked layout. If interrupted, inspect
   the unmarked contents before recovery. No automatic repair or adoption.
3. Attach the same volume to consumers. The startup check verifies the
   ZFS dataset under `bulk/incus/custom`, mount mode, marker, fixed directory
   ownership and permissions. It rejects nested mounts, symlinks in place
   of contract directories and extended ACLs there. It never walks the
   media collection or repairs permissions. The marker detects mistakes
   and cannot authenticate a compromised writer.
4. Keep the shared disk outside owned volume snapshots and rollback.
   Before integrating a production guest, explicitly support the device
   in deployment and restore validation. Fence shared writes during offline
   trials, including background imports and cleanup. The existing managed
   path continues to reject unknown devices. This package alone does not
   authorize a production deployment.

Service backups exclude all of `/data`. There is no offsite copy of the
media through this contract. After a service restore, reattach the original
volume and reconcile the database against current files before resuming
writes. Loss of the volume requires separate recovery or reacquisition.

## Publication and cleanup

Media Sync should own only its configured qBittorrent categories, paths
and status tags. At enrollment create missing entries, accept equivalent
existing paths (including a category relative to the default save path),
and report conflicts without moving torrents. Check the effective save
path on every transfer. Leave global preferences, credentials, unrelated
categories and tracker policies under operator control. Use a receipt in
private persistence keyed by torrent identity. Tags are visible status
and cannot independently authorize deletion.

1. Pull a completed release into `/data/.incoming/<infohash>` as the sync
   user. Verify the manifest and reject traversal, symlinks, special files
   and unrecognized categories. Map remote category roots to
   `/data/torrents/movies` or `/data/torrents/tv`.
2. Inside private staging, explicitly assign the category group and set
   release directories to 0770 and media files to 0664. The group needs
   read and write access for protected hardlinks. The other-read bit lets
   the reader open imported files through the library. Category directory
   permissions prevent other roles from reaching unpublished files.
3. Rename the verified directory atomically into its category without
   overwriting a destination. Let the manager retry completed download
   handling and hardlink into its own library. Never expose partial files.
4. Confirm every expected import before removing staging names. The
   two names refer to the same bytes. Sync can still modify those bytes
   until its links and open descriptors are gone. Keep remote seeding
   independent. Require confirmed import, satisfied seeding policy and
   no retention override before remote deletion.

## Acceptance

Build `checks.x86_64-linux.media-storage` and `media-storage-clippy`.
The [live test](../tests/media-storage-live.py) uses four pre-provisioned
disposable NixOS containers on the restricted `lab-test` remote in project
`test`. Name them `mc-sync`, `mc-movies`, `mc-tv` and `mc-reader`.
Use one initialized `mc-library` volume and the devices above. Provide
Bash, coreutils, util-linux and the built package closure in each guest,
with `/root/media-storage` pointing to the executable. Run
`python3 tests/media-storage-live.py`. The test uses synthetic files,
requires no seedbox credentials and leaves the fixtures running for
inspection. Remove only these test instances and their independent
volume after verification.
