# incus-backup

Host-local Incus/ZFS service capture and encrypted Borg 1 archive runner.
Production deployment uses the Nix package and systemd module; the host does
not need Cargo. Runtime commands are described in [backup operations](../../docs/backup.md),
with the [service contract](../../docs/service-contract.md) and
[restore procedure](../../docs/restore.md) defining lifecycle responsibilities.

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

Local integration tests create encrypted disposable Borg repositories and
exercise archive verification, recovery after commit, and retention. Borg 1
must be available. Nix checks provide the pinned Borg and Rust toolchain.
Live ZFS/Incus tests run only on the synthetic host documented in
[backup testing](../../docs/backup-testing.md). See the
[backup regression guide](../../docs/backup-testing.md) for validation.

The `capture-hostlab` and interruption examples are restricted test
helpers. They are not production entry points. `capture-hostlab` has explicit
fault-injection points used to test durable state transitions; the production
binary has no environment-controlled crash hooks.

Production root rotation uses `run-service NAME` through the credential-bearing
`incus-backup-service@NAME.service` template, then
`with-lock --require-backup NAME UNIX_NANOSECONDS -- COMMAND`. The latter checks
the existing cleaned journal against the current instance UUID and volume set
before starting a lifecycle command. Scheduled `run` still covers all services.

`catalog` lists historical production recovery points as JSON. New captures escrow
the exact immutable Incus image in a separate encrypted archive before data backup
completion. `service-deploy restore prod` provides selection, planning, confirmation
and locked recovery using this package’s verified archive APIs. Image archives are
not selected by per-service pruning.
