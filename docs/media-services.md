# Media services

Prowlarr supplies indexers. Radarr and Sonarr search and submit releases directly
to the remote qBittorrent client. Media Sync pulls completed releases over SFTP.
Only the seedbox participates in the swarm. The Incus site needs no public ports
or exit node. Playback is outside this stack.

## Deployment

1. Update host tools first. Initialize [bulk/library](media-storage.md) once.
   Each service has an independent 4 GiB fast volume for /persist, including its
   Tailscale identity, application secrets and database or receipts. The three
   writers share /data. Prowlarr has no library access. Backups and service
   rollback exclude the entire library. Review pending work against the live
   library after any database restore.
2. Enroll the four guests with their own tags. Give infrastructure administrators
   ownership of tag:prowlarr, tag:radarr, tag:sonarr and tag:media-sync. Grant
   administrators TCP 443 to the first three. Allow Prowlarr to reach both
   managers and both managers to reach Prowlarr over TCP 443. Allow Media Sync
   TCP 443 to both managers. Use full HTTPS tailnet names throughout. Set unique
   logins in the three web apps. Media Sync has no UI or inbound grants.
3. In qBittorrent 5, enable automatic torrent management, use the configured
   default save path and disable queueing and global ratio, seeding time and
   inactivity limits. Disable external cleanup jobs. Reserve two exclusive
   categories. Media Sync creates missing categories and rejects conflicting
   paths. It never changes global preferences.
4. In Radarr and Sonarr enable completed download handling and hardlinks. Add
   the native qBittorrent client using the slot hostname, TLS on port 443,
   URL base `/qbittorrent` and the slot credentials. Start downloads normally.
   Disable removal of both completed and failed downloads. Leave post-import
   category, ratio and time limits unset. Use these mappings with the exact
   download client host and one trailing slash on each mapping path.

| Manager | Category | Remote path relative to save_root | Local mapping | Library root |
| --- | --- | --- | --- | --- |
| Radarr | movies | movies/ | /data/torrents/movies/ | /data/media/movies |
| Sonarr | tv | tv/ | /data/torrents/tv/ | /data/media/tv |

5. Install the following private JSON file at `/persist/media-sync/slot.json`
   owned by media-sync, mode 0600. Obtain the server key independently from the
   provider. Use the same credentials for HTTPS and SFTP. Replace all examples.
   The SFTP root is the absolute path as seen by the SFTP account. Each root
   excludes the category and trailing slash. Restart media-sync after changes.
   Without this file the service waits unconfigured until restarted.

```json
{
  "host": "slot.example.org",
  "username": "slot-user",
  "password": "replace",
  "save_root": "/home/slot-user/torrents/qbittorrent",
  "sftp_host": "files.example.org",
  "sftp_port": 2091,
  "sftp_root": "/home/slot-user/torrents/qbittorrent",
  "sftp_key": "ssh-ed25519 REPLACE",
  "movies": "movies",
  "tv": "tv",
  "radarr": "radarr.example.ts.net",
  "radarr_key": "replace",
  "sonarr": "sonarr.example.ts.net",
  "sonarr_key": "replace"
}
```

6. Check the categories and test the clients. Add both managers in Prowlarr
   using their API keys and tailnet URLs. Configure indexers without seed limits.
   Confirm a test grab and import before enabling automated searches.

## Retention

Check [TorrentLeech's rules](https://wiki.torrentleech.org/doku.php/hnr)
before use. [Register the seedbox](https://wiki.torrentleech.org/doku.php/reporting_a_seedbox)
and monitor [account ratio](https://wiki.torrentleech.org/doku.php/user.ratio).
For a registered user, fully downloaded torrents require 10 days of credited
seeding or a tracker ratio of 1:1. Partial downloads need 1:1. Time does not
clear them. The tracker is authoritative.

Media Sync treats every managed torrent as potentially owing seed time.
It polls about once a minute independently of transfers, applies
`hnr-protected`, sets all three per-torrent limits to unlimited and restarts
stopped completed seeds unless tagged `maintenance`. Check `seed-attention`
for stops, missing working tracker or unexpected states. Investigate partial
downloads manually. A local counter cannot verify announces or tracker credit.
A tag cannot prevent deletion from another client or the provider.

Below 100 GB of reported free space, `seed-review` suggests fully selected,
imported downloads with at least 11 local seed days and no apparent tracker
problem. Use `keep` to suppress the suggestion. Space pressure alone cannot authorize a stop or
deletion. Pause new grabs before exhausting the slot.

1. After checking tracker progress, add `seed-check` in qBittorrent to request
   a review. Media Sync asks qBittorrent to stop only an imported, fully selected
   release with at least 11 local seed days and a working tracker indication.
   Keep `hnr-protected` in place.
2. Wait for `awaiting-clearance`. This takes at least 60 minutes after the
   worker observes the stopped seed. Check the TorrentLeech HnR list after the
   tracker has updated. Remove `seed-check` to cancel and resume if still listed
   or uncertain. An unconfirmed review expires after two hours and seeding
   resumes unless under maintenance.
3. Only if clear and the library is intact, add `tracker-cleared`. **This
   authorizes permanent deletion of the remote torrent and files.** The worker
   rechecks the stopped torrent, category, path, addition time, selected files,
   import receipt and overlapping torrent paths. Early confirmation is ignored.
   Never automate these tags in other applications. Restrict write access to
   qBittorrent to trusted operators. Keep unrelated files and cross-seeds
   outside the managed release paths.

## Transfer recovery

`sync-active` covers a private copy. The worker checks a single top-level
v1 manifest and each piece before atomic publication. Partial selections,
unsupported layouts and collisions require investigation. `sync-complete`
means the local download is available for the manager to retry.
`sync-imported` requires matching import history and a second link for every
file before retiring the download names. Sidecars without matching imports
remain staged for review. History queries inspect up to 1,000 records.
`sync-error` marks failed operations. Inspect journalctl -u media-sync.
The worker retries and never overwrites a published release. A failed copy
can consume additional bandwidth on retry. A private receipt records the hash,
addition time, category, file inodes and cleanup progress. Never use tags alone
to reconcile a restored database or a missing library.
