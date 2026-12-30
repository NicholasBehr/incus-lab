# Regression tests

Run `nix flake check --no-update-lock-file --print-build-logs` on x86_64 Linux.
CI validates the flake independently of the [impact planner](ci-plan.py).
The planner compares the proposed merge or push with its exact base. It
evaluates guest release inputs, check outputs and the two gateway installer
derivations. Evaluating a path does not build its system. The local
`guest-changes` command still evaluates one guest at a time for small machines.

A successful CI push on the same repository's main branch at that exact base
allows reuse of matching check names and output paths. Nix evaluation still
runs the current assertions. New or changed checks remain candidates even if
the guest release version stayed the same. Missing run evidence, including
an API outage, disables baseline reuse. An invalid graph fails planning.
Check the plan summary for the reuse counts and pending checks in each group.

An optional public Cachix cache can satisfy all remaining checks in a group
when their output metadata verifies against the configured key. Otherwise
the runner builds those checks with normal Nix substitution. PRs keep their
offline image checks and have no cache write token. Main pushes prepare the
final images of versioned guests, run their remaining checks on the same
runner, and boot those exact images in place of the generic offline checks.
The required result verifies that each planned job ran successfully. A later
job authenticates the per-guest receipt before signing and publishing.

The Incus host manifest always identifies the current main revision and the
verified host output. A changed gateway bundle or ISO requires a gateway
version increase. Unchanged gateway artifacts need no separate installer job.
The [inventory check](deployment-contract/ci.nix) uses synthetic deployments.
Existing production guest deployment files remain part of release comparison
until the production runtime consumes independent inventory.

To enable the cache, set the repository Actions variables `CI_NIX_CACHE_NAME`
and `CI_NIX_CACHE_PUBLIC_KEY` to the public Cachix cache name and signing key.
Use a cache dedicated to this repository. In GitHub, restrict the
`ci-cache-publish` environment to the branch `main`, then add the cache-scoped
`CI_NIX_CACHE_WRITE_TOKEN` as an environment secret there. This keeps the token
behind GitHub’s branch restriction. Configure the Cachix upstream to include
`cache.nixos.org` to avoid uploading paths already available there.

The job summaries show wall time and the slowest Nix activities. The
`ci-timings-*` artifacts include start offsets and durations for individual
builds and substitutions, which can overlap. On failure, the console shows up
to the last 100 lines (32 KiB), and detailed logs are retained for one day.
Guest publication requires successful main CI checks for the same commit.
CI uses no production credentials.

| Checks | Regression protected |
| --- | --- |
| Rust packages and Clippy | Backup journal/lock recovery, Borg archive integrity and retention; enrollment identity/mount validation; deployment provenance and device boundaries |
| `backup-guests-plan`, `service-devices`, `backup-timer` | Discovery boundaries, canonical volume devices and configured timers |
| `storage-layout`, host build | Disk inventory constraints and composed NixOS configuration |
| `nix-maintenance`, `nix-gc` | Shared host/guest collection policy and isolated real GC preserving recovery roots and old profile generations |
| `network-policy`, `incus-management` | Firewall/peer discovery boundaries and Incus client authentication |
| `guest-persistence`, `service-tailscale`, `exclusive-virtiofs` | Missing/wrong-volume refusal, independent guest state, synthetic host enrollment/Borg export, shared host/guest Tailscale startup gates and exact-device mmap routing |
| `reference-http`, `reference-guests`, `t3code-guest`, `paperless-guest`, `home-assistant-guest` | Listener scope, guest composition, provider compatibility, persistence and service restrictions |
| Formatting, deadnix, Statix, ShellCheck, actionlint | Source and workflow errors |

Package builds test installation compatibility; they do not test live provider
logins. Keep assertions about safety properties rather than incidental package
counts or historical fingerprints.

## Release rehearsal

Use [the disposable backup lab](../docs/backup-testing.md) after backup, storage or
lifecycle changes. Its scripts are deliberately separate from normal CI because
they require real nested Incus, ZFS and Borg. The core cases are discovery,
outage without disruption, capture/upload/commit interruption and replay,
container **and** VirtioFS VM full restore, and actual-image root replacement.
The retained failure scripts cover different durable states; do not replace them
with a happy-path smoke test. Timer and reboot tests cover systemd integration.

For T3 package/module changes, import the single `t3code` artifact into a disposable
host's `test` project and provision two distinct instance names. Set
`user.service.project=test` on both, use separate `NAME-persist` volumes and
`test:NAME:persist:NAME-persist` markers, and enroll only disposable credentials.
Run `tests/t3code-runtime.sh IMAGE_FINGERPRINT` synchronously under the host's
`backup-guests with-lock` for missing/unknown metadata, incorrect markers,
two simultaneous names and root rotation using the actual image. `guest-persistence` also covers runtime identity and API failure in CI.

Before running the filesystem probe, create `/run/t3code-disposable-test` as root
only inside the identified disposable guest. Never run the probe in production.

Run:

- `t3code-filesystem-smoke.sh` as root inside the test guest with T3 running. It
  enters the real unit mount namespace to check allowed writes and denied paths.
- `bash t3code-auth-smoke.sh SESSION_JSON NODE_BINARY active`, then the same
  command with `revoked` after revoking the synthetic session. While active,
  run `NODE_BINARY t3code-ws-smoke.mjs SESSION_JSON SYNTHETIC_PROJECT_PATH`.
  This opens an authenticated terminal, executes a command, checks that its shell
  stays alive and reconnects to the same PTY, then closes it. `T3_TEST_URL` can
  select an isolated loopback server instead of the default port 3773. Session files must be private,
  synthetic and kept outside logs and Git; obtain them through T3's current CLI.
- `enroll-service status` and interactive first-time enrollment with disposable
  identities; verify root rotation retains those identities and workspace data.
- A browser Codex file edit, changed/removed skill validation and a backup/restore
  with database integrity and ownership checks.

Filesystem probes confirm service restrictions, not isolation from T3 state
shared by its agent UID. See [T3 limits](../docs/t3code.md). Record results for the
exact source revision/artifact in release notes; do not carry transient fixture
names, pairing links or chronological investigation logs into operator docs.

For deployment/enrollment changes, also run the following inside the disposable
nested host (the marker `/etc/incus-backup-synthetic-host-lab` is required):

```sh
python3 tests/deploy-guest-live.py SERVICE_DEPLOY_PACKAGE ROOTFS_TAR_XZ METADATA_TAR DEPLOYMENT_NIX
python3 tests/deploy-guest-resources-live.py SERVICE_DEPLOY_PACKAGE SYNTHETIC_DEBIAN_CONTAINER_FINGERPRINT
```

Use the actual T3 build outputs and `guests/t3code/deployment.nix`. The fixture
creates an unprivileged synthetic fetch account, a temporary Git repository and
GitHub API responses; it does not use real GitHub credentials. It verifies
main-only import, digest/checksums, temporary-file cleanup, locked provisioning,
wrong-project rejection before shutdown, root replacement, retained data and
paired recovery snapshot metadata. It checks the service latest alias stored in
Incus, uses that alias for creation, and rejects unknown or remote-qualified
aliases before provisioning. The scripts share `upgrade_fixture.py` to import
distinct pinned releases for forward upgrades. Set `SERVICE_DEPLOY_TEST_PROJECT=prod` **only
inside that marked disposable nested host** to additionally exercise real encrypted
Borg upload/data verification, targeted backup isolation, failed-backup refusal and
stale-success refusal. This mode installs a temporary template using the existing
synthetic Borg unit's credentials; it refuses any non-synthetic repository.

Run `service-restore-live.py` as described in [backup testing](../docs/backup-testing.md#interactive-restore-cli-acceptance) for real container/VM restore selection, image recovery, changed idmaps, retained originals and interrupted-copy blocking. It deliberately ends with a failed fixture for inspection; discard that outer lab after collecting evidence.

The resource fixture requires the same marked host with its synthetic Borg setup.
It repackages the supplied disposable Debian image with synthetic provenance, then
tests real CPU/RAM and root/primary/secondary quota changes, terminal approval and
decline, noninteractive refusal, approval drift, insufficient capacity (injected),
failure after resizing, durable recovery evidence and growth-only recovery. It
uses a minimal health command to exercise the lifecycle independently of T3 or
Paperless. Failed guests/journals remain for inspection; discard the outer lab
after exporting logs. Never pass a production image or run this on the real host.
It removes successful fixtures; on failure,
inspect retained resources and the exact journal before resolving/retrying.
Do not run another lifecycle test concurrently. Allow enough memory or temporary
swap for NixOS VM tests; this test uses the CLI's own lifecycle locking.

For storage lifecycle changes, additionally build `deployment-fixture-image` and
`deployment-fixture-metadata`, then run the dedicated reusable two-volume fixture
inside the same marked disposable nested host:

```sh
SERVICE_DEPLOY_TEST_PROJECT=prod python3 tests/deploy-guest-storage-live.py SERVICE_DEPLOY_PACKAGE ROOTFS_TAR_XZ METADATA_TAR_XZ tests/deploy-guest-definition.nix
```

This verifies inline yes/no approval, pool capacity reporting, stale approval refusal, in-place quota
growth, fast-to-bulk relocation, native corruption rejection and paired root/data
rollback. Newer writes are read from retained snapshots before explicit removal.
Cleanup is asserted after success and an inspected failed-copy recovery: no
leftover temporary mounts/directories, restore volumes, fixture resources,
configuration, account or lifecycle failure marker. Unexpected failures preserve
resources for inspection; discard the task-owned outer lab after collecting logs.

Run `python3 tests/hostlab-retention.py SERVICE_DEPLOY_PACKAGE` after lab setup
and before the intentionally failing recovery fixture. It uses a separate encrypted
synthetic repository and the append-only SSH key. Native Borg retention preview
and commit must agree; managed snapshots on both roles and unattached retained
copies expire together. Holds, clone dependencies, manual snapshots and the test
project survive. An injected deletion failure must block maintenance until the
operation ID is inspected/resolved; retry and fixture cleanup are verified.
After all local fixture resources are removed, pruning must still retain the
same policy-selected Borg history for the removed service.

Run `python3 tests/hostlab-backup-removal.py BACKUP_GUESTS_BINARY` after both
`hostlab-full-restore.sh` rehearsals and before intentionally failing recovery
fixtures. It tests the configured append-only credential, native logical archive
and exclusive-image deletion, shared-image preservation, live and removed guest
history, confirmation/drift/failure cleanup, future capture and separate
full-access compaction. Committed segment bytes must survive append-only removal.

`hostlab-backup-cli.py RUNNER` runs only on the disposable marked backup host. It
checks scoped backup and retention approvals, inspection without mutation,
approval drift, history metadata versus full data/image verification, and scheduled
noninteractive execution using the configured append-only identity.
