# backup-guests

Host-local Incus/ZFS service capture and encrypted Borg 1 archive runner.
Production deployment uses the Nix package and systemd module; the host does
not need Cargo. Runtime commands are described in [backup operations](../../docs/backup.md),
with the [service contract](../../docs/service-contract.md) and
[restore procedure](../../docs/restore.md) defining lifecycle responsibilities.

```sh
cargo fmt --check
cargo clippy --lib --bins --locked -- -D warnings
cargo test --lib --bins --locked
```

Local integration tests create encrypted disposable Borg repositories and
exercise archive verification, recovery after commit, and retention. Borg 1
must be available. Nix checks provide the pinned Borg and Rust toolchain.
Use `nix build "path:$PWD#checks.x86_64-linux.rust-clippy" --no-link`
from the repository root for all targets and integration tests; this also supplies
the private adapter for the pinned Borg API.
Live ZFS/Incus tests run only on the synthetic host documented in
[backup testing](../../docs/backup-testing.md). See the
[backup regression guide](../../docs/backup-testing.md) for validation.

The `capture-hostlab` and interruption examples are restricted test
helpers. They are not production entry points. `capture-hostlab` has explicit
fault-injection points used to test durable state transitions; the production
binary has no environment-controlled crash hooks.

Production root rotation uses `backup-guests-rotation@NAME.service` in
per-instance mode or `backup-guests-service@NAME.service` in shared mode, then
`with-lock --require-backup NAME UNIX_NANOSECONDS -- COMMAND`. The latter checks
the existing cleaned journal against the current instance UUID and volume set
before starting a lifecycle command. Scheduled `run --yes` still covers all services.

`history [NAME]` lists historical production recovery points; `--json` provides
structured output and `--verify` checks archived contents and referenced images.
Only `restore PROJECT` takes a project. Capture and retention target `prod`.
`run [NAME]` and `prune [NAME]` preview and ask once, with `--plan` for inspection
and `--yes` for systemd or explicitly approved automation. New captures escrow
the exact immutable Incus image in a separate encrypted archive before data backup
completion. `backup-guests restore prod` provides selection, planning, confirmation
and locked recovery using this package’s verified archive APIs. Image archives are
not selected by per-service pruning.

`remove NAME` explicitly forgets this host's selected service history after
preview and confirmation, using the append-only key. It removes only images no
remaining managed recovery point references. Borg checks the approved native
archive IDs under its exclusive delete lock; compaction is separate. The existing
lifecycle journal records the approved inventory and blocks work after failure.
