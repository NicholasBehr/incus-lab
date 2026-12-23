# Guarded host updates

Work on one physical or cloud machine at a time from a trusted workstation.
Keep an independent console open. For the lab, check all four ESPs and local
signing keys using [host operations](host-operations.md). For the cloud, check
the [provider console and rescue path](incus-cloud.md). An update never runs
Disko or installs an operating system onto a disk.

The running system and every candidate must include the versioned
`/etc/incus-platform.json` host management manifest. Use the manual boot
procedure for the first upgrade from an older system. Machine identity,
host name, host management protocol, Secure Boot mode, NixOS state version,
Incus package and ZFS package act as compatibility checks. If a boundary
changes, review the database, pool, firmware and migration implications
separately. The tool cannot infer whether arbitrary activation code migrates
persistent data. Keep irreversible migrations out of temporary activations.

## Set up a new host

First complete console login and Tailscale enrollment. Verify the new
machine ID at the console, add its profile to the workstation inventory,
and independently confirm both the SSH destination and host name. Host
management uses a named fleet entry and takes the host once after the verb.
Do not combine it with `--profile` or `-H`. These examples use a full Git
commit ID from the reviewed main branch. Check CI for that exact commit.

```sh
host=incus-cloud
revision=$(git rev-parse --verify 'origin/main^{commit}')
deploy hosts
deploy host doctor "$host"
deploy host setup "$host" "$revision"
deploy host generations "$host"
```

Setup checks the workstation backup identities, enrolls GitHub on the host
and creates or reuses the persistent admin checkout. An existing checkout
must be clean and use the canonical HTTPS origin. It ends on the reviewed
detached commit. Preserve local branches and edits separately. GitHub
access must be limited to the repository and artifact reads. Keep provider
credentials, vault access and the Storage Box administrator key off-host.

Backup timers follow the selected Nix configuration. Setup does not enable
them. Verify enrollment, recovery and the expected backup policies before
enabling scheduled capture in a reviewed configuration.

## Plan and activate

```sh
deploy host pending "$host"
deploy host upgrade "$host" "$revision" --plan
deploy host upgrade "$host" "$revision"
```

The plan fetches main into a temporary directory, checks that the requested
commit belongs to its history, builds that commit and runs a NixOS dry
activation. The CLI trusts your independent review of the supplied hash.
It does not verify GitHub CI results or commit signatures. Check the printed
system paths, changes, affected guests and downtime. Leave room for the
closure and previous generations. The free-space floors are 2 GiB each on
/nix and /persist and 64 MiB per boot mount.

Applying a plan requires fresh approval. A transient host unit acquires
the backup lifecycle lock, checks the running generation and guest
identities, and rechecks storage, timers and backup freshness. Active
backup and sync jobs can block the update. Avoid starting new jobs until
the change is confirmed.

**Userspace trial.** The running generation changes temporarily. The
previous generation remains selected for boot. Keep the operation ID.
Open a fresh workstation connection and check SSH, sudo, applications and
network isolation. Confirm within five minutes of the start of activation.
The command rechecks host health before selecting the new generation for
boot. To abandon the trial explicitly use `expire` in place of `confirm`.

```sh
deploy host pending "$host"
deploy host confirm "$host" "$id"
```

A dropped SSH connection leaves the local worker running. An unconfirmed
trial or failed activation triggers an attempted return to the old system.
The deadline and timer depend on the host and worker continuing to run.
Power loss, a hung activation or loss of the worker can require console
repair. Inspect the lifecycle marker after an automatic rollback.

**Boot changes.** Changes to the kernel, initrd, kernel arguments, firmware
or kernel modules select a generation for the next boot. Arrange application
downtime and check console access before rebooting. An unrelated reboot will
also select the staged generation. No userspace trial timer survives reboot.

```sh
deploy host reboot "$host" "$id"
# Reconnect and inspect guest and backup state after startup.
deploy -H "$host" status
backup -H "$host" doctor
deploy host confirm "$host" "$id"
```

If the boot fails, select the previously working generation at the console.
Check mount identities, profiles, Incus and guest health. After reconciling
any lifecycle marker, use `deploy host expire "$host" "$id"` to reselect
the previous generation when it is running. Never approve a mismatched host,
guest identity or volume. For an incompatible generation, follow the
[manual recovery procedure](host-operations.md#recover-the-host).

## Review and recover

```sh
deploy host generations "$host"
deploy host rollback "$host" "$generation" --plan
deploy host rollback "$host" "$generation"
```

A generation number identifies an existing local Nix system. Use the same
trial or staged-boot procedure as for an upgrade. Host rollback leaves
persistent writes in place. For guest data recovery, use a paired guest
image and volume backup.

Pending state and completed records live in
`/var/lib/incus-backup/host`. Inspect `deploy host pending "$host"` and the
unit shown there. On the host, review `journalctl -u "incus-host-$id"`,
`/var/lib/incus-backup/journals/.lifecycle`, current and boot profiles, and
guest state. The host operation ID and backup lifecycle ID are distinct.
Resolve an interrupted lifecycle only after repair and inspection with
`sudo backup-guests resolve-lifecycle "$lifecycle_id"`. Acknowledgment does
not repair a machine. Recheck the pending host operation and backup health
before resuming scheduled work.
