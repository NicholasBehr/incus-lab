# Regression tests

Run `nix flake check --no-update-lock-file --print-build-logs` on x86_64 Linux.
This is the same entry point used by CI on every push and PR. The build workflow
also runs it before exporting a guest. CI uses no production credentials.

| Checks | Regression protected |
| --- | --- |
| Rust packages and Clippy | Backup journal/lock recovery, Borg archive integrity and retention; enrollment input validation |
| `incus-backup-plan`, `service-devices`, `backup-timer` | Discovery boundaries, canonical volume devices and configured timers |
| `storage-layout`, host build | Disk inventory constraints and composed NixOS configuration |
| `network-policy`, `incus-management` | Firewall/peer discovery boundaries and Incus client authentication |
| `guest-persistence`, `exclusive-virtiofs` | Missing/wrong-volume refusal and exact-device mmap routing |
| `reference-http`, `reference-guests`, `t3code-guest` | Listener scope, guest composition, provider compatibility, persistence and service restrictions |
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
`incus-backup with-lock` for missing/unknown metadata, incorrect markers,
two simultaneous names and root rotation using the actual image. `guest-persistence` also covers runtime identity and API failure in CI.

Before running the filesystem probe, create `/run/t3code-disposable-test` as root
only inside the identified disposable guest. Never run the probe in production.

Run:

- `t3code-filesystem-smoke.sh` as root inside the test guest with T3 running. It
  enters the real unit mount namespace to check allowed writes and denied paths.
- `bash t3code-auth-smoke.sh SESSION_JSON NODE_BINARY active`, then the same
  command with `revoked` after revoking the synthetic session. While active,
  run `NODE_BINARY t3code-ws-smoke.mjs SESSION_JSON`. Session files must be private,
  synthetic and kept outside logs and Git; obtain them through T3's current CLI.
- `service-enroll status` and interactive first-time enrollment with disposable
  identities; verify root rotation retains those identities and workspace data.
- A browser Codex file edit, changed/removed skill validation and a backup/restore
  with database integrity and ownership checks.

Filesystem probes confirm service restrictions, not isolation from T3 state
shared by its agent UID. See [T3 limits](../docs/t3code.md). Record results for the
exact source revision/artifact in release notes; do not carry transient fixture
names, pairing links or chronological investigation logs into operator docs.
