# Media services

Prowlarr supplies indexers. Radarr and Sonarr search and submit releases directly
to the remote qBittorrent client. Media Sync pulls completed releases over SFTP.
Only the seedbox participates in the swarm. The Incus site needs no public ports
or exit node. Playback is outside this stack.

## Deployment

1. Update host tools first. Initialize [bulk/library](media-storage.md) once.
   Each service has an independent fast volume for /persist, including its
   Tailscale identity, application secrets and state. Recyclarr uses 2 GiB
   and the other guests use 4 GiB each. The three writers share /data.
   Prowlarr and Recyclarr have no library access. Backups and service
   rollback exclude the entire library. Review pending work against the live
   library after any database restore.
2. Enroll the five guests with their own tags. Give infrastructure administrators
   ownership of tag:prowlarr, tag:radarr, tag:sonarr, tag:media-sync and tag:recyclarr. Grant
   administrators TCP 443 to the first three. Allow Prowlarr to reach both
   managers and both managers to reach Prowlarr over TCP 443. Allow Media Sync
   and Recyclarr TCP 443 to both managers. Use full HTTPS tailnet names throughout.
   Set unique logins in the three web apps. Neither worker needs inbound grants.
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

## Recyclarr

The [versioned configuration](../guests/recyclarr/recyclarr.yml) selects
TRaSH HD and UHD Bluray + WEB for Radarr and WEB-1080p and WEB-2160p for Sonarr.
It syncs quality sizes across each manager and maintains custom formats and
scores for those profiles. Unmatched scores in managed profiles reset to zero.
Review existing profiles before enabling sync. Assign profiles to titles in
the managers. The guest does not choose which titles should upgrade.

Install `/persist/recyclarr.env` as a root-owned file with mode 0600.
Use the managers' actual tailnet names and private API keys.

```dotenv
RADARR_URL=https://radarr.example.ts.net
RADARR_API_KEY=replace
SONARR_URL=https://sonarr.example.ts.net
SONARR_API_KEY=replace
```

Run `systemctl restart recyclarr-check` then `systemctl start recyclarr`.
Check `journalctl -u recyclarr` for results. The timer runs daily with up
to 30 minutes of jitter. It skips sync until the environment file exists.
The guest fetches current upstream guide data over HTTPS, so recommendations
can change between guest releases. It needs no seedbox credentials.

Offline health checks parse both instances using isolated local providers
and validate saved mapping files. An unenrolled guest uses placeholder
values for this check only. The timer stays inactive without a NIC.
Restore the private volume with the matching root to recover mappings.
Review manager state before resuming sync because restoring this worker
cannot revert changes already applied to Radarr or Sonarr.

## Retention

Check [TorrentLeech's rules](https://wiki.torrentleech.org/doku.php/hnr)
before use. [Register the seedbox](https://wiki.torrentleech.org/doku.php/reporting_a_seedbox)
and monitor [account ratio](https://wiki.torrentleech.org/doku.php/user.ratio).
For a registered user, fully downloaded torrents require 10 days of credited
seeding or a tracker ratio of 1:1. Partial downloads need 1:1. Time does not
clear them. The tracker is authoritative.

Media Sync polls the two managed categories about once a minute, independently
of transfers. It sets unlimited share limits and never stops or deletes remote
torrents. The operator decides when to reclaim space in qBittorrent.

| Tag | Meaning |
| --- | --- |
| `hnr-fulfilled` | All files selected and complete, at least 11 days of local seeding and a qBittorrent ratio strictly above 1.0 |
| `sync-imported` | The local import and staging cleanup completed |
| `seed-attention` | Check the tracker or client state |

The first two tags are independent. Look for **both** before manually removing
a torrent and its files. The first tag is a local estimate of tracker credit.
Media Sync removes it if the counters no longer qualify. Check tracker credit
if announces failed or statistics disagree. Space pressure never triggers
cleanup. Before the seeding goal is met, the worker restarts stopped completed
seeds unless tagged `maintenance`. Afterwards it respects a manual stop.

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
