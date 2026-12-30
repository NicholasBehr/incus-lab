# Media Library storage

Media Library uses the service identity `media-library`. One unprivileged
container owns the **only** attachment of the Incus ZFS filesystem
`bulk/media-library-data`. Its database, receipts, slot credentials, Tailscale state and
SFTP identity live on the backed-up fast volume at `/persist`. Its second
volume is an exclusive unbacked filesystem at `/data`, excluded from Borg. Losing bulk
loses the library. Restoring the private database never restores library bytes.

## Initial deployment

Check the pool and project budget for the 4 TiB quota. Deployment creates
`<instance>-data` automatically. Keep the filesystem when removing the guest.
Recovery requires that volume and leaves its current contents intact.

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
virtual source and destination paths for each file. A local socket helper runs
as the corresponding manager without capabilities. It opens each destination
beneath that manager's library without following symlinks or crossing mounts.
It verifies the recorded inode, length, owner, mode and exactly two links
before the worker unlinks the private staging names. Only after the pinned
file has one link does the helper grant owner write (0644). The worker waits
for confirmation before marking the release `sync-imported`.

An interrupted retirement retries from the receipt and import history. Missing
history, a moved destination or an extra link can prevent completion. Check
the worker and `media-handoff-movies@*` or `media-handoff-tv@*` journals
before intervening. SSHFS may briefly cache the previous mode. Retry Organize
after it refreshes. Completed receipts are never swept or rewritten. Remote
removal remains manual.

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
`/data` masked. One pre-upgrade snapshot set covers both owned volumes.
The next healthy upgrade with verified backup supersedes the set. Deleted files can
continue consuming quota until then. After network release, explicit local restore
retains newer writes separately. Offsite restore recovers only `/persist` and
requires the original `/data` filesystem.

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
the test-only `ml89-media-library-data` attachment on the owner. The test checks both
categories and removes only its random fixtures. Remove the test guests and
volumes after the rehearsal.
