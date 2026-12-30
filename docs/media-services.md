# Media services

Prowlarr supplies indexers. Radarr and Sonarr search and submit releases directly
to the remote qBittorrent client. Media Library pulls completed releases over SFTP.
Only the seedbox participates in the swarm. The Incus site needs no public ports
or exit node. Enrolled Radarr and Sonarr guests automatically configure
[Jellyfin scan notifications](jellyfin.md#event-driven-scans).

## Deployment

Media Library, Radarr, Sonarr, Prowlarr and Recyclarr accept automatic minor
and patch releases after a verified nightly backup. Approve the first upgrade
from a manual release separately for each guest. Check `deploy status` for
the installed policy. Major releases and deployment contract changes still
require operator review. See [upgrade policy](deploy-console.md).

1. Update host tools first. Check the [library quota](media-storage.md) before deployment.
   Each service has an independent fast volume for /persist, including its
   Tailscale identity, application secrets and state. Recyclarr uses 2 GiB
   and the other guests use 4 GiB each. Media Library also owns a 4 TiB volume on bulk at `/data`.
   Prowlarr and Recyclarr have no library access. Offsite backups exclude
   the library. The local pre-upgrade snapshot includes it. Review pending work against the live
   library after any database restore.
2. Enroll each guest in Tailscale using the exact MagicDNS label and tag
   below. Enable tailnet HTTPS and give infrastructure admins ownership of
   the tags. Set unique web logins and configure indexers without seed limits.
   Review the Recyclarr profiles below before applying enrollment.
3. Use a **dedicated** qBittorrent 5 slot. The global settings below affect
   all torrents on that slot. Disable external cleanup and set the default
   save root before enrollment. Reserve the movies and tv categories.
   Use the same login for HTTPS and SFTP. Obtain the Ed25519 SHA256
   fingerprint independently from the provider.

## Seedbox policy

Media Library enforces these settings on APPLY and every minute afterwards,
including after a guest upgrade with existing enrollment. The probe only
reads preferences and category paths. The worker sends changed fields only,
logs corrections without credentials and reads back the result.

- Follow [TorrentLeech's rules](https://wiki.torrentleech.org/doku.php/qbit_dht)
  and disable DHT, PeX and Local Peer Discovery. Disable anonymous mode and
  automatic tracker additions, including URL lists where supported.
- Use automatic management for new torrents. Disable queueing and all three
  global share limits. Use Stop as the fallback action in place of removal.
- Set unlimited share limits on torrents in the two managed paths. Verify
  corrections by hash. Leave listening ports, rate and connection limits,
  encryption, and existing torrent locations alone.

Missing categories are created on apply. Conflicting roots or category paths
block reconciliation before preference changes. Inspect `journalctl -u
media-library` and correct conflicting paths manually. A failed readback
also blocks transfers for that pass. This worker cannot prevent an external
change from taking effect between polls. Before rolling back or retiring the
worker, review the provider settings. They persist independently of Incus.

## Tailnet permissions

Use the exact guest names `radarr`, `sonarr`, `prowlarr`, `media-library` and
`recyclarr`. Each guest uses its matching tag, for example `tag:radarr`.
Use the [tailnet policy](tailscale.md) for service grants and tag ownership.

Grant TCP 443 to administrators for the three web apps. Grant Prowlarr TCP
443 to both managers and both managers TCP 443 to Prowlarr. Grant Media Library
and Recyclarr TCP 443 to both managers. All application URLs use full
MagicDNS names and HTTPS.

Keep interactive SSH limited to the Incus host. Infrastructure administrators need
TCP 22 and Tailscale SSH check access to `admin` on `tag:incus-host`.
Grant Radarr and Sonarr only TCP 2222 to Media Library for restricted SFTP.
Neither manager needs a host disk attachment. Recyclarr needs no inbound grant.

## Interactive enrollment

On an administrator workstation with Nix, Tailscale CLI, OpenSSH and
`stty`, run from this checkout while connected to the tailnet.

```console
nix run path:.#media-enroll
```

After APPLY, the wizard pairs both managers with the library and checks
their SSHFS views before applying the native download client settings.
The public keys are pinned under `/persist/library-keys`. On a mismatch,
stop and follow the [rotation procedure](media-storage.md#recovery-and-maintenance).

The wizard verifies the online `incus-lab` host and `tag:incus-host` in
Tailscale status. Enter the host sudo password once at the hidden prompt
in a private terminal. One Tailscale SSH session pipes requests through
fixed Incus exec commands to the five production guests on this host.
Only enroll after deployment has completed and outside maintenance.
The host transports sensitive data in memory. It stores no enrollment
file and needs no media tooling or additional sudo rule. Each guest
checks its own persistence, Tailscale name and tag, then runs the receiver
as its service account. The workstation relays the manager keys in memory.
Enter the seedbox hostname, HTTPS port
and base (defaults 443 and `/qbittorrent`), credentials, absolute qBittorrent
save root, SFTP endpoint, absolute SFTP root and verified fingerprint.
Exclude categories and trailing slashes from both roots. Media Library tests
the pinned SFTP login, qBittorrent preferences and existing category paths
before the wizard requests `APPLY`. Applying enrollment enables the global
[seedbox policy](#seedbox-policy).

Each guest persists its own configuration under `/persist/<role>` with
mode 0600. Only Media Library receives SFTP settings. The managers also receive
the shared slot login. Only Prowlarr, Recyclarr and Media Library receive both
manager keys. Prowlarr registers both applications with full sync. Each
manager enables hardlinks and completed download handling, configures a
native qBittorrent client, disables completed and failed removal, and adds
its own root and mapping.

| Manager | Category | Remote path relative to save root | Local mapping | Library root |
| --- | --- | --- | --- | --- |
| Radarr | movies | movies/ | /data/torrents/movies/ | /data/media/movies |
| Sonarr | tv | tv/ | /data/torrents/tv/ | /data/media/tv |

Reserve the `incus-lab-` client and application names. Review existing
manual entries before enrollment. Unrelated records and old mappings are
retained. The guest units reapply saved links on networked boot and retry
failures every two minutes. Media Library reloads on its next guard cycle.
Enrollment across guests is sequential. Rerun after partial failure or
credential rotation, then confirm a test grab and import.

## Recyclarr

The [versioned configuration](../guests/recyclarr/recyclarr.yml) selects
TRaSH HD and UHD Bluray + WEB for Radarr and WEB-1080p and WEB-2160p for Sonarr.
It syncs quality sizes across each manager and maintains custom formats and
scores for those profiles. Unmatched scores in managed profiles reset to zero.
Review existing profiles before enabling sync. Assign profiles to titles in
the managers. Both synced profiles in each manager allow upgrades according
to their guide settings.

After sync, Add New prefers **UHD Bluray + WEB** for movies and **WEB-1080p**
for series when the browser has no valid saved profile. Before sync the
normal first available profile is used. Fresh forms monitor the movie or
all episodes and search on add. Check the search box and profile once in
existing browsers because saved selections take precedence. Adding a series
can start searches for every missing monitored episode.

Changing a profile or monitoring a title does not start a backlog search.
For an existing missing title, use its automatic search once, then check
Activity and History. This deployment never submits a bulk search.

The next successful sync enables [TRaSH naming](https://recyclarr.dev/reference/configuration/media-naming/)
for new movie and episode imports, including daily and anime episodes.
The Jellyfin templates add [tmdbid-N] to movie folders and filenames and
[tvdbid-N] to series folders. Episodes and seasons use the guide defaults.
Existing files stay in place. Use each manager's rename preview before
choosing to rename old files. Manual naming overrides are replaced on sync.

Run these commands inside the Recyclarr guest. They use the enrolled HTTPS
endpoints and API keys. No extra grants or credentials are required.

```console
media-policy audit
media-policy reconcile --plan
media-policy reconcile
```

The hourly `media-policy-audit` timer only reads settings. Audit returns
nonzero on drift or failure. The plan lists proposed changes and returns
success for actionable drift. BLOCKED or UNREACHABLE requires attention
even in plan mode. Each manager is evaluated independently. Check
`journalctl -u media-policy-audit -u recyclarr` for details.

After each successful native sync, Recyclarr runs reconciliation and
reads back the result. For guide drift run `systemctl start recyclarr`.
The audit checks provider IDs, renaming, upgrade flags and positive scores
on both required profiles. Recyclarr remains responsible for detailed
templates and individual scores. A failed guide check blocks all policy
writes to that manager.

Policy enables video analysis, hardlinks, completed download handling
and free space checks. It sets Propers and Repacks to Do Not Prefer,
removes illegal characters instead of replacing them, and disables extra
file imports, empty folder creation, the recycling bin and automatic
unmonitoring on deletion. The Sonarr EXCEPTION records our decision to
keep episodes monitored on network storage. Connection setup and remote
path mappings stay local to the managers.

Only unchanged factory profiles with their original
IDs and no references from titles, Radarr collections or import lists are
eligible for deletion. No titles are reassigned. To retain a particular
default, rename it before upgrading. When updating Arr versions, compare
the two fixtures in `packages/media-library/src/links` with fresh
`GET /api/v3/qualityprofile` responses. They store the common ordered
quality tree once and the enabled IDs per profile.

Upgrade Recyclarr and check both managers before upgrading Radarr and
Sonarr. Rolling back Recyclarr alone does not undo naming or profile
changes. Recover prior settings from the affected manager's paired
backup following the [restore procedure](restore.md), preserving newer writes.

Enrollment writes native `/persist/recyclarr/secrets.yml` and triggers a sync.
Check `journalctl -u recyclarr` for results. The timer runs daily with up
to 30 minutes of jitter. It skips sync until the secrets file exists.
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

Media Library polls the two managed categories about once a minute, independently
of transfers. It sets unlimited share limits and never stops or deletes remote
torrents. The operator decides when to reclaim space in qBittorrent.

| Tag | Meaning |
| --- | --- |
| `hnr-fulfilled` | All files selected and complete, at least 11 days of local seeding and a qBittorrent ratio strictly above 1.0 |
| `sync-imported` | The local import and staging cleanup completed |
| `seed-attention` | Check the tracker or client state |

The first two tags are independent. Look for **both** before manually removing
a torrent and its files. The first tag is a local estimate of tracker credit.
Media Library removes it if the counters no longer qualify. Check tracker credit
if announces failed or statistics disagree. Space pressure never triggers
cleanup. Before the seeding goal is met, the worker restarts stopped completed
seeds unless tagged `maintenance`. Afterwards it respects a manual stop.

## Transfer recovery

Follow `journalctl -fu media-library` inside the library guest. During
SFTP copies the worker logs byte counts and average decimal MB/s roughly
every ten seconds and on completion. These are transport counters. Only
the publication message confirms that the manifest and piece checks passed.
Single-file releases use up to eight rclone streams for large files,
including files nested in a release folder. Multi-file releases keep four
parallel files with up to four streams each. Small files may use fewer.

`sync-active` covers a private copy. The worker checks a single top-level
v1 manifest and each piece before atomic publication. Partial selections,
unsupported layouts and collisions require investigation. `sync-complete`
means the local download is available for the manager to retry.
`sync-imported` requires matching import history and a second link for every
file before retiring the download names. Sidecars without matching imports
remain staged for review. History queries inspect up to 1,000 records.
`sync-error` marks failed operations. Inspect journalctl -u media-library.
The worker retries and never overwrites a published release. A failed copy
can consume additional bandwidth on retry. A private receipt records the hash,
addition time, category, file inodes and cleanup progress. Never use tags alone
to reconcile a restored database or a missing library.
