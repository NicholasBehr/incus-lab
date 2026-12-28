# Media Library storage

Media Library uses the service identity `media-library`. One unprivileged
container owns the **only** attachment of the Incus ZFS filesystem
`bulk/library`. Its database, receipts, slot credentials, Tailscale state and
SFTP identity live on the backed-up fast volume at `/persist`. Its second
volume is an exclusive unbacked filesystem at `/data`, excluded from Borg. Losing bulk
loses the library. Restoring the private database never restores library bytes.

## Initial deployment

Use an empty independent filesystem with a quota that fits the actual pool
and project budget. For example, after checking free space and current use,
an operator can provision a 1 TiB initial quota on the host.

```console
sudo backup-guests with-lock -- incus --force-local --project prod storage volume create bulk library size=1TiB zfs.block_mode=false
```

The host checks the disk type, pool, privileges and exclusive attachment.
The owner checks the exact ZFS source and initializes only an empty filesystem.
It rejects a missing device, nested mounts, foreign marker, unexpected ownership,
permissions or ACLs. No migration from the experimental shared library is provided.
Use [guest enrollment](media-services.md#interactive-enrollment) after all
five guests have started and their Tailscale identities are approved.

## Filesystem and permissions

| Owner path | Client path | Authority |
| --- | --- | --- |
| `/data/.incoming` | None | Worker only |
| `/data/movies/torrents/movies` | Radarr `/data/torrents/movies` | Worker publishes and retires, Radarr reads and links |
| `/data/movies/media/movies` | Radarr `/data/media/movies` | Radarr manages library names |
| `/data/tv/torrents/tv` | Sonarr `/data/torrents/tv` | Worker publishes and retires, Sonarr reads and links |
| `/data/tv/media/tv` | Sonarr `/data/media/tv` | Sonarr manages library names |

One SSHFS mount per manager preserves link and rename operations within a
single category. The server listens on loopback behind Tailscale Serve TCP
2222. OpenSSH enforces separate chroots and keys, internal SFTP, no shell,
no forwarding and no symlink or attribute mutation. No client gets the
other category or private staging. Do not enable Arr permission changes.
An imported file can be renamed, replaced or unlinked by its manager.
It cannot be edited in place through a protected staging link.

After checking lengths and v1 pieces, the worker records the inodes, changes
file ownership with CAP_CHOWN and publishes by no-replace rename. The client
owns the mode 0444 file so Linux protected hardlinks work. Only the worker
can remove staging names. It checks the manager's reported download ID and
virtual source path for each file, verifies the original inode and link count
locally, then retires the release privately and rechecks before unlinking.
SSHFS client inode numbers cannot prove import. Missing evidence retains the
staged release. Remote removal remains manual.

## Recovery and maintenance

The wizard exchanges public Ed25519 keys only. The private keys never leave
their guest except in encrypted backups. Reruns reject different pins.
To rotate, stop affected transfers, compare the public fingerprints on both
guests, revoke the obsolete server authorization and replace the matching pin
under `/persist/library-keys` under operator control. Restart SFTP to terminate
existing sessions and repeat enrollment. Never accept an unverified replacement.

A disconnected mount can require reopening a file. The underlying mountpoint
is inaccessible to the application. A paired manager checks the source
and category directories before starting. Network-fenced trials run with
`/data` masked. An owner upgrade takes a separate no-expiry `trial-*`
snapshot of bulk while stopped. It is removed after normal boot and health
verification, including a successful paired rollback. On interruption, inspect
the lifecycle journal and retained snapshot before resolving the operation.
Never automatically rewind bulk, which may have received newer writes.

## Optional playback

No player or user grant is deployed. A future player can import
[the read-only client](../modules/nixos/library-reader.nix) with its numeric
uid, gid and online unit name. Provision its private Ed25519 key as
`/persist/library-reader/identity` and pin the owner's key in
`known_hosts` for `[media-library]:2222`. Pass only the base64 field of the
reader public key to `library-pair reader` on the owner. Grant only the
player tag TCP 2222 to the owner. The separate SFTP jail contains read-only
binds of published movies and TV. rclone exposes these without a disk cache.
No playback key is installed by the Arr wizard.

## Acceptance

Run `python3 tests/media-storage-live.py` against paired disposable
`ml89-media-library`, `ml89-radarr` and `ml89-sonarr` containers on `lab-test`.
Use test-only Tailscale identities, individual fast persistence volumes and
the test-only `mc-library` attachment on the owner. The test checks both
categories and removes only its random fixtures. Remove the test guests and
volumes after the rehearsal.
