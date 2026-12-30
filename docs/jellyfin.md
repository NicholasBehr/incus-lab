# Jellyfin

The `jellyfin` container uses two CPUs, 2 GiB RAM, a 32 GiB replaceable
root and a 16 GiB fast volume for Jellyfin metadata, accounts, plugins,
the database, Tailscale identity and reader keys. Nightly backups cover
`/persist`. Cache, transcodes, logs and the private migration trial use
the replaceable root. Check available project memory before provisioning.
The declared services together can exceed the host's 32 GiB project limit.

## Automatic hardware selection

Use the [render-only host policy](incus.md#container-render-access) and
a host lifecycle package that accepts Jellyfin. The Nix image pins Jellyfin
FFmpeg, the Intel drivers, OpenCL and synthetic clips. At every boot,
including a fenced upgrade, `jellyfin-video` runs the
[codec probe](../packages/jellyfin-codecs/src/main.rs) before Jellyfin.
The probe has its own account, render access and no library credentials.
It requires hardware H.264 decoding and encoding. Only a fresh GPU-less
test guest can run the offline trial without a device.

The probe requires all 12 frames of each clip to pass through hardware.
It checks MPEG-2, VC-1, H.264, HEVC including 10-bit and range extensions
through 12-bit, VP8, VP9 and AV1. Grouped profile switches require every
tested format in the group. It tests H.264, HEVC and AV1 output, low-power
H.264 and HEVC bitrate control, and HDR10 conversion with OpenCL and Intel
VPP. Jellyfin chooses the actual path according to the client and source.
Direct play does not use an encoder. Low-power bitrate control can depend
on host HuC firmware.

The probe writes the following files under `/persist/jellyfin-video`.

- `latest` lists the capabilities that passed the last complete probe.
- `baseline` records the last accepted set. A successful superset replaces
  it automatically. A lost capability fails the unit and guest health,
  blocking promotion. The probe leaves the previous baseline and policy
  intact on a regression.
- `encoding.xml` supplies the settings for both the trial and normal
  application. Dashboard changes to encoding and network settings are
  replaced at startup. The application account cannot change the baseline.

Compare `diff -u /persist/jellyfin-video/{baseline,latest}` in Bash and
inspect `journalctl -b -u jellyfin-video` before recovering a failed
upgrade. Save diagnostics before restoring a shutdown snapshot. Check the
device mapping, firmware and drivers first. For an intentional hardware
downgrade, review the lost features, stop playback under the lifecycle
lock, retain the old baseline under a different name and rerun the probe
on the replacement hardware before releasing the network. A fresh baseline
requires H.264 support. Never reset it just to pass a failed upgrade.

To rehearse a regression on the lab Intel GPU, run
[the test](../tests/jellyfin-codecs.sh) in a disposable offline guest with
the render mapping. It breaks a scratch VC-1 clip, verifies rejection and
then simulates newly available support. It never changes the live baseline.

## Pairing

Use a host release with Jellyfin pairing support. The pairing step works
with Jellyfin 1.0.0 and the existing Media Library reader account.

1. Check that `media-library` is running on the same host with its SFTP
   service active. Apply the [tailnet policy](../tailnet.hujson) for TCP
   2222 from `tag:jellyfin` to `tag:media-library`. Keep Jellyfin HTTPS
   restricted to trusted administrators until setup is complete.
2. Accept credential setup during creation or run `deploy setup jellyfin`
   on the workstation. Enroll Tailscale as `tag:jellyfin` and accept
   read-only pairing. Use full setup even if Tailscale is already enrolled.
   A credential-specific setup skips pairing.
3. Under the lifecycle lock, the host exchanges only public keys, pins
   the SFTP host key and verifies the read-only mount and both directories.
   It stops the disposable trial and starts Jellyfin and Tailscale Serve.
   Accept the backup prompt and check `deploy status jellyfin --details`.
4. Open the Tailscale HTTPS URL and create the administrator. Finish setup
   with the two existing libraries. Check `deploy health jellyfin` and force
   a lower bitrate in a client to verify `h264_qsv` in the transcode log.

Repeated setup accepts the same identities and preserves live playback.
Media Library supports one pinned reader. If a key differs, inspect both
identities and any pending lifecycle operation before retrying. Verify
the next backup covers both guests' updated pins.

### Manual pairing on earlier hosts

1. Deploy and enroll the guest with Tailscale as `tag:jellyfin`. Apply the
   [tailnet policy](../tailnet.hujson) allowing TCP 2222 to `tag:media-library`.
   Keep HTTPS restricted to trusted administrators until the first administrator
   has finished setup. No SSH server or public listener is required on Jellyfin.
2. As the operator, read the second field of
   `/persist/library-reader/identity.pub` in Jellyfin. On Media Library,
   supply that single base64 field on stdin to `library-pair reader`.
   Obtain the owner's public key with `echo public | library-pair public`.
3. Verify the public keys over the trusted bootstrap channel. As root in
   Jellyfin create `/persist/library-reader/known_hosts` with exactly one
   line, replacing KEY with the owner's base64 field.

   ```text
   [media-library]:2222 ssh-ed25519 KEY
   ```

   Never copy private keys or replace a mismatching pin without investigating.
   Restart the guest through the locked lifecycle procedure. Check
   `systemctl status jellyfin-video library-reader jellyfin` and `guest-health --json`.
4. Open the guest's Tailscale HTTPS URL and create the administrator.
   The setup wizard should already list both libraries. Finish setup without
   adding them again. Force a lower bitrate in a client and check the
   transcode log for `h264_qsv`.

## Libraries

The [guest declaration](../guests/jellyfin/default.nix) defines **Movies**
at `/data/movies` and **TV Shows** at `/data/tv`. On each start the guest
checks the read-only mount, then prepares Jellyfin's native virtual folders.
Offline trials apply the same declarations only to the disposable copy.
No API key is needed.

The guest disables writes beside media and real-time filesystem monitoring.
Imports from Radarr and Sonarr can trigger scans as described below.
Metadata preferences such as language and provider order stay editable.
If a declared name has a conflicting type or path, or another library
already uses that path, startup stops for review. Reconcile the declaration
with the existing library before retrying. Avoid deleting and recreating
libraries to resolve a name conflict.

### Event-driven scans

Apply the [tailnet policy](../tailnet.hujson) and upgrade all three guests.
Radarr can signal Movies on TCP 8921 and Sonarr can signal TV Shows on TCP
8922. Each port is forwarded through Tailscale Serve to a loopback socket.
Only a fixed refresh request and acknowledgement cross the tailnet.

Finish the Jellyfin setup wizard normally. Within about a minute,
`jellyfin-scan-key.timer` provisions the privileged `incus-lab-scans` key.
It needs no administrator password. The guest generates a random UUID,
registers it in Jellyfin's SQLite `ApiKeys` table as the Jellyfin user,
then verifies authenticated access and both declared libraries over loopback.
This depends on the pinned Jellyfin schema. Offline trials skip provisioning.

The root-only directory `/persist/jellyfin-events` holds the pending token
across interrupted attempts and the verified `key` across upgrades. An
existing key takes precedence. A different token with the reserved name
blocks enrollment. Inspect `journalctl -u jellyfin-scan-key` before resolving
a conflict. Never put the key in Nix or either manager.

Revoking an enrolled key in Dashboard → API Keys disables the integration.
The guest leaves the enrolled file in place to respect revocation. To recover
or rotate, create a replacement key under a different name and run this in
a root shell inside Jellyfin. Paste the replacement at the hidden prompt.

```sh
systemd-ask-password 'Jellyfin scan API key' | jellyfin-scan-key
```

The command validates both libraries before replacing the key. Verify a scan
and revoke the old key if it is still active.

At boot and on media enrollment each manager reconciles the
`incus-lab-jellyfin` custom script notification. Imports, upgrades, renames
and deletions mark a refresh pending on persistent storage. The sender
batches events, waits eight seconds for the reader cache, then requests a
scan. Events arriving during delivery form another batch. Failed deliveries
retry after a minute, including when Jellyfin has no key yet. An
acknowledgement means Jellyfin accepted the job. Indexing is asynchronous.

The receiver refreshes the declared library. For an empty library it requests
a full scan so Jellyfin discovers the first item. Keep Jellyfin's scheduled
scan (every 12 hours by default) for missed events and changes made outside
the managers. A manual scan is also available in the dashboard.

Check `journalctl -u jellyfin-connect -u jellyfin-notify` on the manager
and `journalctl -u 'jellyfin-refresh-*@*.service'` on Jellyfin.

The owner exposes only published movies and TV through a restricted read-only
SFTP jail. The root-managed rclone mount also enforces read-only access.
Jellyfin can read both categories and its own persistent state, including
plugin data. It cannot read the SFTP private key. Treat plugins as trusted.
If the mount fails, restore connectivity and restart the reader and Jellyfin
before scanning. Revoke access by removing the reader authorization on the
owner and terminating existing sessions.

## Recovery

Before pairing or during fenced upgrades a local trial starts Jellyfin
on a disposable copy of its data. This tests migrations without committing
scans against missing media. Allow sufficient free root space for the copy.
A healthy trial does not establish playback readiness. Check the paired
mount after network release. Restore the matching root and backed-up
`/persist` together, preserving later writes separately. Library bytes belong
to [Media Library](media-storage.md) and are outside this backup.
