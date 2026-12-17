# Nextcloud

The NixOS guest runs Nextcloud 35, Nextcloud Office powered by Euro-Office,
PostgreSQL, Redis and RabbitMQ. The Nixpkgs pin supplies Nextcloud and the
Euro-Office connector. The root image packages the pinned
Nextcloud Office Document Server release and generated fonts. The initial
container limit is 4 GiB RAM and two vCPUs.

## Storage

| Volume on `fast` | Mount | Quota | Contents |
| --- | --- | --- | --- |
| `NAME-persist` | `/persist` | 32 GiB | Application configuration and secrets, PostgreSQL, Office state and queues, and Tailscale identity |
| `NAME-persist-data` | `/persist-data` | 1 TB | Nextcloud data, including files, versions, trash and app data |

Both filesystem volumes must be attached and guarded before the application
starts. `guest-state prepare --initialize` writes `.incus-service-volume` at
the root of each volume. Nextcloud's installer writes its own `.ncdata`
marker in `/persist-data/nextcloud`. Caches and the application root can be
recreated. Both volumes belong to the same backup and restore point.

## Provision and enroll

Follow the [deployment runbook](deployment.md#build-import-and-create) to build
the `nextcloud` artifact from a verified `main` commit and import it. On the
Incus host, create the production guest using the imported image alias.

```sh
sudo deploy-guest create prod nextcloud IMAGE
```

From the guest console, enroll Tailscale and create a local administrator
interactively.

```sh
enroll-service enroll tailscale
systemctl restart service-tailscale-activate service-tailscale-serve
nextcloud-occ user:add --group=admin ADMIN_USERNAME
tailscale serve status
nextcloud-occ eurooffice:documentserver --check
```

Enable tailnet HTTPS and grant the intended clients access to TCP 443.
Serve terminates TLS on that port. Nextcloud uses the root path and Office uses
`/office/` on the same hostname.
Nginx proxies and serves from loopback. Keep the enrolled DNS name stable across
root rotation. A shared secret generated on `/persist` authenticates Office
requests, and the Office processes use loopback for Nextcloud downloads and saves.
The Office proxy drops incoming Nextcloud cookies before forwarding requests to
Document Server.
New documents use Euro-Office’s default formats: DOCX, XLSX and PPTX.

Nextcloud bundles the rotating-code provider. If it is disabled, enable it with
`nextcloud-occ app:enable twofactor_totp`. Each user can then scan their QR
code in their personal Security settings and generate recovery codes. After
users have enrolled, an administrator can enforce two-factor authentication
for selected groups or for everyone in Administration Settings → Security.
Nextcloud desktop and mobile clients use the browser-based Nextcloud login flow.

From a client with the TCP 443 grant, sign in and save a test document in Office.
Once enrollment and application checks pass, use the
[backup runbook](backup.md) to capture and verify the first off-host recovery
point for both volumes and the image.

## Administration overview

The guest schedules eligible daily cron jobs for 02:00–06:00 UTC and allocates
32 MiB for OPcache interned strings. After root rotation, check that
`nextcloud-occ config:system:get maintenance_window_start` prints `2`.
Recheck OPcache in Administration Settings → Overview after normal traffic
has warmed the cache.

If Overview reports pending MIME type migrations, verify a fresh recovery
point for both volumes and the image. During low usage, have the operator run
the following once in the guest, coordinated with backups and root rotation.
The repair can run other expensive steps and may take a long time.

```sh
nextcloud-occ maintenance:repair --include-expensive
nextcloud-occ setupchecks
```

Nextcloud 35.0.4 recommends PostgreSQL 14 through 18. Nextcloud and Office
share a PostgreSQL 19 cluster in this guest. Keep the package and existing
data directory together. Switching the package to 18 cannot downgrade the
cluster, and changing the directory could start an empty cluster. Recheck
support on upgrade. Any move to 18 requires a separately rehearsed logical
migration of both databases and verification of both applications.

Log Reader requires file logging. This guest uses PHP error logging, so
inspect the PHP-FPM journal with `journalctl -u phpfpm-nextcloud`. The NixOS
module disables Nextcloud's built-in integrity checker for the packaged code.
The single PHP server needs no multi-server ID. AppAPI deployment is relevant
only for external apps. Set a phone region if local numbers are needed, and
configure and test outgoing mail before relying on email delivery.

## Rehearsal and recovery

Build `nextcloud-container-image` and `nextcloud-container-metadata` sequentially
with one Nix job and one core. Run the `nextcloud-guest` check. Use the restricted
`lab-test` remote and distinct, smaller test volumes. The full 1 TB data quota
does not fit the test project's current storage limit. Initialize both markers
with `guest-state prepare --initialize` after attaching the test volumes, then
restart the guest. Use synthetic accounts, files and a test Tailscale identity.

Verify WebDAV read/write, Office conversion and concurrent editing, and both
directions of the Office connection. Test rotating-code login with a disposable
account and confirm the Incus bridge cannot reach the app or its dependencies.
Rehearse a clean stop under load, then verify the acknowledged edits after
restarting. The Office drain unit asks the document server to flush edits while
Nextcloud, its database and Redis, and the Office converter are still running.

Follow [deployment](deployment.md) for coordinated root rotation. Rehearse
backup and [restore](restore.md) using both volumes and the exact archived root
image. A database or app migration may make the old root incompatible with
newer volume state. If paired recovery is required, restore the old image and
both volumes from the same verified recovery point. Writes made after that point
are outside the restore.
