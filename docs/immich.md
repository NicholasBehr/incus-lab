# Immich

The `immich` guest is an unprivileged NixOS container.

## Photo library and access

One regular account owns the Immich-managed library.
All phones upload directly to that account through the Immich app over Tailscale.
Reserve a separate `admin` account for administration. Keep administrator
credentials off everyday mobile clients. Restrict first administrator setup
to the operator before granting phones access. Keep database, queue and
machine learning endpoints private to the guest. External libraries and
importing an existing photo collection are outside the initial scope.

Enable Live Photos, face recognition and people grouping, semantic search,
duplicate detection, reverse geocoding, map browsing and video transcoding.
Run machine learning locally on the CPU. Use Intel Quick Sync for video
transcoding. The server needs read/write access to `/dev/dri/renderD128`
through the guest's `render` group. Keep the Intel kernel driver on the host.
The machine learning unit has no GPU access.

The server tests a one-frame H.264 hardware encode before starting. Only a
disposable `test` guest without a render node selects software transcoding.
The [deployment definition](../guests/immich/deployment.nix) opts into
`intel_render`. The deployment and recovery tools check the project's
[render-only policy](incus.md#container-render-access), character device and
Intel vendor before creating, rotating or restoring Immich. They attach the
device directly to the instance and reject changed or inherited mappings.
The default profile stays unchanged. Verify hardware transcoding in `test`
before production deployment.

## Configuration ownership

Nix defines storage paths, database and queue connections, network exposure,
authentication policy, machine learning settings, job concurrency, resource
limits, logging and health checks. Declare only the Immich settings needed
to enforce these policies. Keep those settings read-only in the administration
interface. Supply secrets at runtime from protected state on `/persist` and
keep their values out of Git, the Nix store and logs.

Use Immich to manage accounts, passwords, albums, sharing within the tailnet,
personal preferences and library organisation. Leave those settings editable
by the appropriate users. Preserve them across restarts, upgrades and restores.
Startup must never reset them to packaged defaults.

## Release policy

Select the latest stable upstream Immich release independently of the OS
package set. The [package](../guests/immich/package.nix) pins
[v4.0.0](https://github.com/immich-app/immich/releases/tag/v4.0.0). Nix extracts
the server, web client, geodata and core plugin from digest-checked application
layers in the upstream amd64 release. It runs the server under systemd with
Nix-provided Node.js 26, libvips 8.19 and Jellyfin FFmpeg. No Docker daemon,
nested container or runtime package installation is required.

The machine learning service builds from the matching source tag. Its model
library revision and JPEG XL wheel follow the release's Python dependency
pins. Model weights download into the root cache on first use after a root
change. Allow outbound access for model downloads. Map browsing uses the
upstream map tiles.
Update all of these pins together, including the libvips revision from the
release's build lock. Check the component versions and hashes before promotion.

For each update, verify mobile client compatibility, database and vector
extension support, migration requirements and the recovery procedure before
rotating the root. Follow the [service contract](service-contract.md) for the
verified pre-upgrade backup and retained image. Document any writes that could
be lost when recovering the previous root and data together.

## Storage and recovery

| Mount | Initial pool | Quota | Contents |
| --- | --- | --- | --- |
| `/persist` | `fast` | 32 GiB | PostgreSQL 19, Redis append-only queue, application state and Tailscale identity |
| `/persist-data` | `fast` | 1 TB | Complete managed media tree including uploads, originals, profile pictures, previews, thumbnails and transcoded videos |

Validate both mounts and their service identity markers before starting any
writer. If either mount is missing or incorrect, fail startup without creating
a replacement database or media tree on the root. Keep the guest paths stable
so the media volume can move to `bulk` later. The 1 TB quota includes generated
media.

Use the existing [daily backup and retention policy](backup.md). Capture both
volumes in full at one consistent recovery point. Do not add path exclusions.
Only disposable temporary files and caches that repopulate automatically may
live solely on the replaceable root. Preserve pending jobs across restarts
and root rotation or reconcile them automatically from durable state. No
operator should have to rerun media processing jobs after routine rotation.

The host backs up the stopped database cluster and media together. The
separate Immich scheduled SQL dump is disabled. Restore both volumes with
the corresponding root before starting the service. Preserve the numeric
IDs for Immich (33810), Redis (33811) and the NixOS PostgreSQL user.

## Provisioning and capacity

Use native NixOS services in an unprivileged container with nesting disabled,
HTTPS through Tailscale Serve, local PostgreSQL with compatible vector
extensions and a local Redis-compatible queue. Package dependencies at build
time. Use the standard guest deployment and enrollment workflows.

Start testing with four logical CPUs, 6 GiB RAM, a 32 GiB root and one worker
each for machine learning, transcoding and thumbnail generation. Validate
peak memory use during simultaneous uploads, indexing and video processing
while other guests are active. Keep uploads and browsing responsive. Reduce
background concurrency if pressure causes stalls or out-of-memory kills.

Before provisioning, verify that the host has the updated production limits
of 20 GiB RAM and 2560 GiB on `fast`. One T3 instance, Nextcloud, Paperless
and Home Assistant total 14 GiB in declared limits. Immich uses the remaining 6 GiB of the production
budget. With the full 6 GiB test budget, that leaves a nominal 6 GiB for
the host and ZFS on a 32 GiB machine. An in-place restore retains the stopped
original. Incus counts its memory limit too, so plan an extra 6 GiB of
production admission capacity for that operation. Keep test workloads out
of that recovery window.

Check [project budgets](incus.md#resource-budgets) before deployment.
The five deployment definitions request 2 TB plus 372 GiB on `fast` for
roots and custom volumes. That leaves about 325 GiB of the 2560 GiB
production cap for images and growth. Retaining the original Immich guest
and volumes during recovery adds another 1 TB plus 64 GiB in quotas.
Before an in-place restore, check physical space and arrange temporary
project capacity for both copies and images. Stopping a guest alone does
not free project quota. Use smaller synthetic volumes in the test project.

Follow the [deployment runbook](deployment.md#build-import-and-create) with
guest kind `immich`. The operator must create the first administrator over
loopback from a private root console before enrolling Tailscale. Run the
following in Bash with tracing disabled. Enter a unique password at the prompt.

```bash
immich-health
read -r -p 'Administrator email: ' email
read -rs -p 'Administrator password: ' password
printf '\n'
printf '%s' "$password" | jq -Rs --arg email "$email" '{name:"admin",email:$email,password:.}' |
  curl -fsS --json @- http://127.0.0.1:2283/api/auth/admin-sign-up |
  jq -e '.isAdmin == true'
unset password email
```

Only after this returns true, run `enroll-service enroll tailscale` and
`systemctl restart service-tailscale-activate service-tailscale-serve`.
Verify `tailscale serve status`. Grant only intended devices access to HTTPS
on the guest. Sign in as administrator and create a regular account for the
phones. Use this account to enable automatic uploads in the mobile app.

## Operational health

Run `immich-health` inside the guest. It checks the volume guards, PostgreSQL
and VectorChord, Redis append-only persistence and the local API, then
reports free space on both volumes. Machine learning outages produce a
warning so uploads and browsing can continue. Verify Tailscale HTTPS
separately after enrollment.

After a root rotation the server waits for network startup and the local
inference worker's readiness check. A failed worker does not prevent API
startup. The [package](../guests/immich/package.nix) gives new per-asset
smart search, face detection and OCR jobs up to seven attempts with
exponential backoff starting at ten seconds. This gives the worker about
ten minutes to recover. Existing failed jobs retain their original retry
policy. Review failures after extended outages in Immich administration.

Check failed and waiting jobs in Immich administration. Inspect
`journalctl -b -u immich-server` for encoding retries and
`journalctl -b -u immich-machine-learning` for model download errors.
Monitor the age of the last verified recovery point on the host. Keep
backup credentials and host management access outside the guest.

## Acceptance tests

Rehearse the pinned image in disposable infrastructure with synthetic photos,
Live Photos, videos, accounts and credentials. Use the [backup lab](backup-testing.md)
for real Incus, ZFS and Borg recovery tests.

Run [the smoke test](../tests/immich-smoke.sh) inside a fresh test guest as
root with `bash immich-smoke.sh seed`. It creates two synthetic accounts and
keeps a private fixture in `/persist/immich-smoke`. Rebuild the stopped guest
with the original volumes attached, then run `bash immich-smoke.sh verify`.
The first verification resumes an HEVC upload at byte 4096, links the video
to a synthetic still and decodes the H.264 playback stream. Rebuild again
and repeat verification to check that the pair survives. The test also
checks original bytes, album and preference persistence, duplicate detection,
account privileges, previews and semantic search. It requires `test` or the
specifically marked synthetic guest in the [nested recovery lab](backup-testing.md#immich-recovery).

For hardware acceptance, set `REQUIRE_QSV=1` on both invocations with a
fresh fixture. The test checks server and machine learning device visibility
and requires the Immich log to confirm Quick Sync encoding and decoding
without a software retry. A software-only run cannot satisfy this check.

Run `bash immich-smoke.sh outage` once in the same disposable guest.
It stops the inference worker, uploads and downloads another image, checks
that all three inference queues delay their work for retry, starts the
worker and checks that the queues drain and the image becomes searchable.

| Scenario | Evidence required |
| --- | --- |
| Access and startup | Reject incorrect or missing mounts. Verify HTTPS from an authorized phone, deny direct bridge access and confirm the regular account cannot administer the service. |
| Configuration ownership | Verify an administrator cannot override Nix-managed job concurrency. Change a personal preference and create an album in Immich. Rotate to a root with a different concurrency limit and verify the new limit takes effect while the preference and album survive. |
| Interrupted upload | Disconnect during a large video upload, then resume the app. Verify one complete asset after retry and compare downloaded bytes with the source. Allow for [iOS background scheduling](https://docs.immich.app/features/mobile-backup/). |
| Storage exhaustion | Exercise each volume quota separately. Failed uploads must surface an error. After freeing space, verify existing originals and retry the upload successfully. |
| Processing failure | Stop the machine learning worker during indexing. Verify uploads and browsing continue, then confirm queued work drains after recovery. |
| Video acceleration | Check the server can access the Intel render node and the machine learning unit cannot. Transcode a synthetic video and verify Quick Sync was used without a software retry. Check playback and compare the original download byte for byte. |
| Routine rotation | Rotate with pending work and empty root caches. Verify the same Tailscale identity, working models, intact previews and playback, and automatic completion of pending jobs. |
| Backup and restore | Restore the matching image and both volumes into an isolated guest. Compare hashes for originals and both Live Photo components. Verify privileges, albums, people, search, previews and playback. |
