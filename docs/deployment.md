# Deploy and rotate T3 Code

Run the Incus commands below on your workstation with an operator credential that
can manage the selected project. Each command is one line; stop at the first error. Replace
uppercase placeholders. Agent credentials remain restricted to `test`.

The host's backup lock needs a separate host terminal (console or Tailscale SSH).
Production Incus API access alone cannot acquire that lock. Read the
[T3 limits](t3code.md) before deploying; building an artifact is not acceptance.

## 1. Build and import

1. In GitHub Actions, run **Build guest** on `main`, selecting **t3code**; download and unpack the successful `t3code-COMMIT` artifact into a new release directory.
2. Open a terminal in that directory and choose your configured production remote:
   ```sh
   remote=YOUR_PROD_REMOTE
   ```
3. Choose `prod` for production or `test` for a disposable deployment:
   ```sh
   project=prod
   ```
4. Choose a lowercase instance name unique across your tailnet; it becomes both hostnames:
   ```sh
   name=t3-work
   ```
5. Confirm the remote and project:
   ```sh
   incus project show "$remote:$project"
   ```
6. Verify the downloaded files (on macOS use `shasum -a 256 -c SHA256SUMS`):
   ```sh
   sha256sum -c SHA256SUMS
   ```
7. Check that the release is `guest=t3code`, `project=runtime`, and the source revision matches the reviewed GitHub run:
   ```sh
   cat release.txt source-revision.txt
   ```
8. Read the revision for the image alias:
   ```sh
   revision=$(cat source-revision.txt)
   ```
9. Import both files into `prod`; the glob selects the supplied `.gz` or `.xz` metadata file:
   ```sh
   incus image import metadata.tar.* rootfs.tar.xz "$remote:" --project "$project" --alias "t3code-$revision"
   ```
10. Display the image and record its fingerprint:
   ```sh
   incus image info "$remote:t3code-$revision" --project "$project"
   ```
11. Set that immutable fingerprint for the following commands:
   ```sh
   image=APPROVED_FINGERPRINT
   ```

Retain this release directory and the previous working release beyond GitHub's
30-day artifact expiry. Use these same image bytes for every instance and both
projects. Each instance needs its own independent volume and separately enrolled
credentials. Tests must use disposable identities and volumes; never clone an
enrolled production persistence volume into `test`.

The guest reads its hostname from Incus metadata and the declared project from
`user.service.project`. Set that value to the actual Incus project: the guest API
exposes this operator-supplied setting, not an independently attested project name.
Missing/unknown settings fail startup. The expected volume marker is
`PROJECT:NAME:persist:NAME-persist`; an instance rename therefore requires an
explicit identity/volume migration, not just `incus rename`.

## 2. Hold the lifecycle lock

Before first deployment or root rotation, open a terminal **on the Incus host**
and run this one-line guard. Use the installed host backup runner, which shares
`/var/lib/incus-backup/journals` with the backup service:

```sh
sudo incus-backup with-lock -- /run/current-system/sw/bin/bash -c 'read -r -p "Lock held. Type complete only after all lifecycle checks pass: " result && test "$result" = complete'
```

Wait for **Lock held** before continuing in your workstation terminal. Leave the
host terminal open throughout the operation. Type `complete` there only after
all checks pass. On failure, enter `failed`; the durable marker remains for
inspection. If the lock terminal disconnects or exits unexpectedly, stop further
mutations and inspect the lifecycle marker. Do not run backups while holding this
lock. This is a manual operator procedure, not unattended deployment automation.

## 3. First deployment only

Hold the lock from section 2. These steps require a new instance and a new
`${name}-persist` volume; an existing name is a reason to stop, not to overwrite it.
The example uses 2 CPUs, 4 GiB RAM, 12 GiB root and 32 GiB persistence; check your
project budget before proceeding. Nesting is required by the tested Codex runtime;
the container remains unprivileged.

1. Create the independent filesystem volume:
   ```sh
   incus storage volume create "$remote:fast" "${name}-persist" --project "$project" --type filesystem size=32GiB zfs.block_mode=false
   ```
2. Create the stopped container from the approved image:
   ```sh
   incus init "$remote:$image" "$remote:$name" --project "$project" -c limits.cpu=2 -c limits.memory=4GiB -d root,size=12GiB -c security.privileged=false -c security.nesting=true -c snapshots.schedule= -c user.service.revision="$revision" -c user.service.project="$project" -c security.guestapi=true
   ```
3. Attach persistence independently of instance deletion:
   ```sh
   incus config device add "$remote:$name" persist disk --project "$project" pool=fast source="${name}-persist" path=/persist
   ```
4. Inspect the expanded configuration: require the intended NIC, unprivileged/non-ephemeral container, canonical persistence device, and no proxy or extra host mounts:
   ```sh
   incus config show "$remote:$name" --expanded --project "$project"
   ```
5. Inspect the volume: require filesystem content, block mode disabled, and only this guest as owner:
   ```sh
   incus storage volume show "$remote:fast" "${name}-persist" --project "$project"
   ```
6. Boot for initialization; the absent marker must prevent T3 and Tailscale startup:
   ```sh
   incus start "$remote:$name" --project "$project"
   ```
7. Verify the real mount and stopped application units, then initialize the new marker without overwriting an existing one:
   ```sh
   incus exec "$remote:$name" --project "$project" -- /run/current-system/sw/bin/bash -lc 'set -e; service-enroll identity; mountpoint -q /persist; if systemctl is-active --quiet t3code tailscaled; then exit 1; fi; test ! -e /persist/.incus-service-volume; set -o noclobber; printf "%s:%s:persist:%s-persist\n" "$1" "$2" "$2" > /persist/.incus-service-volume' _ "$project" "$name"
   ```
8. Restart gracefully so activation creates the persistent directories and ownership:
   ```sh
   incus restart "$remote:$name" --project "$project" --timeout 120
   ```
9. Verify the mount guard, T3 service and local HTTP response:
   ```sh
   incus exec "$remote:$name" --project "$project" -- /run/current-system/sw/bin/bash -lc 'for unit in t3code; do systemctl is-active --quiet "$unit" || exit 1; done; curl --fail --silent --output /dev/null http://127.0.0.1:3773/'
   ```
10. Type `complete` in the host lock terminal; continue with enrollment below.

## 4. Enroll and verify

1. Open an interactive root shell in the guest:
   ```sh
   incus exec "$remote:$name" --project "$project" -- /run/current-system/sw/bin/bash -l
   ```
2. Enroll Tailscale and follow its approval link:
   ```sh
   service-enroll enroll tailscale
   ```
3. Enroll Codex through its device login:
   ```sh
   service-enroll enroll codex
   ```
4. Enroll GitHub through its interactive login:
   ```sh
   service-enroll enroll github
   ```
5. Enroll the Incus agent certificate, issued by the host administrator with access to `test` only:
   ```sh
   service-enroll enroll incus-test
   ```
6. Verify all declared credentials:
   ```sh
   service-enroll status
   ```
7. Verify Serve and its HTTPS proxy (allow startup retries to finish):
   ```sh
   tailscale serve status
   ```
8. Exit the guest shell:
   ```sh
   exit
   ```
9. Open `https://NAME.YOUR-TAILNET.ts.net` using your chosen name, pair using T3's current CLI procedure, and verify a Codex file edit; confirm no Funnel and no direct bridge/LAN application access.
10. Configure [host backups](backup.md), obtain a verified off-host archive and rehearse [restore](restore.md) before relying on production data.

Enter credentials only at provider prompts. The agent's Incus credential is
separate from your production-capable operator credential.

## 5. Rotate an existing root

Repeat section 1 for the new release, setting `revision` and `image` to its values.
Before proceeding, retain the old root/revision, verify a recent off-host archive,
record its possible data-loss window, and review database migration compatibility.
If that window is unacceptable, obtain an off-host copy of the exact pre-upgrade
state before allowing migration. These steps assume T3 is normally running. Its Incus name and `user.service.project`
must remain unchanged across rotation. For an older deployment missing that key,
set it under the lifecycle lock before rebuilding:

```sh
incus config set "$remote:$name" user.service.project="$project" --project "$project"
```

1. Inspect the guest and check for manual instance snapshots; resolve any snapshots explicitly before rebuild:
   ```sh
   incus info "$remote:$name" --project "$project"
   ```
2. Acquire the host lifecycle lock using section 2.
3. Choose a unique recovery-point name:
   ```sh
   point="pre-upgrade-$(date -u +%Y%m%dT%H%M%SZ)"
   ```
4. Stop gracefully; abort if shutdown fails:
   ```sh
   incus stop "$remote:$name" --project "$project" --timeout 120
   ```
5. Confirm the guest is stopped:
   ```sh
   incus info "$remote:$name" --project "$project"
   ```
6. Snapshot its persistence volume:
   ```sh
   incus storage volume snapshot create "$remote:fast" "${name}-persist" "$point" --project "$project"
   ```
7. Verify the recovery snapshot exists before replacing the root:
   ```sh
   incus storage volume snapshot show "$remote:fast" "${name}-persist" "$point" --project "$project"
   ```
8. Replace only the root with the approved image:
   ```sh
   incus rebuild "$remote:$image" "$remote:$name" --project "$project"
   ```
9. Record the deployed source revision:
   ```sh
   incus config set "$remote:$name" user.service.revision="$revision" --project "$project"
   ```
10. Start the guest:
    ```sh
    incus start "$remote:$name" --project "$project"
    ```
11. Verify the mount guard, T3, persisted credentials and local HTTP (allow network retries to finish):
    ```sh
    incus exec "$remote:$name" --project "$project" -- /run/current-system/sw/bin/bash -lc 'for unit in t3code t3code-serve; do systemctl is-active --quiet "$unit" || exit 1; done; service-enroll status && curl --fail --silent --output /dev/null http://127.0.0.1:3773/'
    ```
12. Verify the same tailnet identity, browser access, retained workspace and a Codex edit; then type `complete` in the host lock terminal.
13. Obtain a verified post-upgrade backup; retain the previous root and pre-upgrade snapshot through the rollback window.

The independent volume preserves credentials, databases and workspace data.
The new root updates packages, units and packaged skills. Never use forced
shutdown or automatically roll back persistent data. A future service with
`/persist-data` needs both volumes snapshotted during the same stopped interval.

On failure, inspect and repair the service before resolving the exact lifecycle
ID on the host with `sudo incus-backup resolve-lifecycle ID`. If the old code is
not proven compatible with current data, [restore](restore.md) requires the old
root paired with matching pre-upgrade data and explicit acceptance of lost later
writes. Fence the original Tailscale identity before starting a restored copy.

References: [image import](https://linuxcontainers.org/incus/docs/main/reference/manpages/incus/image/import/),
[root rebuild](https://linuxcontainers.org/incus/docs/main/reference/manpages/incus/rebuild/),
[volume snapshot inspection](https://linuxcontainers.org/incus/docs/main/reference/manpages/incus/storage/volume/snapshot/show/).
