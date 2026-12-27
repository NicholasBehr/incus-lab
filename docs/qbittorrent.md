# qBittorrent

The unprivileged container runs qBittorrent-nox with two CPUs, 2 GiB RAM and an
8 GiB replaceable root. It uses the Tailscale exit node `gateway-nl-01`
(`100.115.67.92`). A replacement gateway with a different address requires a
guest release. No public ports are forwarded. Outbound peer connections can
carry uploads and downloads. Unsolicited public peer connections cannot reach
this guest.

## Before deployment

1. Update the host deployment and backup tools together. Use the
   [deployment procedure](deployment.md) to import the verified image.
2. Provide the independent Incus ZFS filesystem custom volume `bulk/media` in
   the same project. Leave its top directory root-owned, traversable by readers
   and unwritable by group and others. Use matching unprivileged container ID
   maps. The guest creates `.qb-incoming` (0700) and `library` (0755) as UID
   985 if missing. It rejects conflicting ownership or modes. Give other
   services a read-only attachment and index only `/data/library`.
3. Keep MagicDNS, HTTPS certificates and the Dutch exit route enabled. Add
   `"tag:qbittorrent": ["group:infra-admins"]` under `tagOwners` and merge
   these entries into the existing grants. Check for broader grants as well.

```json
[
  {"src":["group:infra-admins"],"dst":["tag:qbittorrent"],"ip":["tcp:443"]},
  {"src":["tag:qbittorrent"],"dst":["autogroup:internet"],"via":["tag:gateway-nl"],"ip":["*"]}
]
```

Create the service using the imported image and enroll Tailscale with
`enroll-service enroll tailscale` in the guest. Check `tailscale status`,
`tailscale serve status` and `guest-health --json`. Use the HTTPS URL from
Serve. In a private root console read `/run/qb-private/startup` for the
current temporary password, log in as `admin` and set a permanent password.
Treat Web UI access as administrative. Keep authentication enabled and leave
the generated API key intact. The local health check and publisher use it.
Deploying starts qBittorrent with its legal notice acknowledged.

## Storage and normal operation

| Mount | Purpose | Service backup |
| --- | --- | --- |
| `/persist` on fast, 4 GiB | Profile, resume records, credentials, Tailscale identity | Nightly and before upgrades |
| `/scratch` on fast, 256 GiB | Incomplete downloads, completed files and seeding | Excluded |
| `/data` on bulk | Independently managed media library | Excluded |

Keep the default save paths, network binding and completion hook. Download
whole torrents. qBittorrent writes to `/scratch/incomplete` and completes
into `/scratch/downloads`. Its service cannot access `/data`. The completion
hook wakes a separate Rust publisher. A timer retries missed and failed work
every minute. The publisher uses the local API, reads the completed files,
stages a copy under `/data/.qb-incoming` and atomically renames the directory
to `/data/library/<infohash>` without replacing an existing entry. Keep the
hidden `.qb-published` marker for retry detection. The publisher can write
the library, so its account and guest root are trusted.

Wait for **media-copied** before removing a torrent. **media-error** means
check `journalctl -u qb-media`, available space, the save path and any name
collision. The UI does not enforce this wait. The default ratio limit of 1
stops seeding. Adjust limits in the UI if needed. Select file deletion when
removing a stopped torrent to reclaim scratch space. Removing only the entry
leaves files behind. Manage the published copy separately.

## Failure and recovery

The app binds to `tailscale0`. nftables restricts its UID to tunnel traffic
and established local Web UI replies. Private resolver settings send DNS
queries through the same tunnel. The publisher can only contact the local
API. Local health remains available offline and does not prove exit-node
reachability. Check IPv4 and IPv6 public addresses from the app's network
context after changing the gateway.

During an upgrade the host detaches media and the NIC, checks the candidate
offline and retains a local scratch checkpoint until healthy startup. For an
interrupted operation inspect the lifecycle marker and checkpoint before
reconciliation. A historical restore creates empty scratch and preserves the
previous volumes when present. The guest moves old resume data into
`/persist/qbittorrent/recovered-<uuid>` for manual review. Re-add only wanted
downloads. Restore or reattach the independent library separately. Losing the
library or scratch loses any sole copy there.
