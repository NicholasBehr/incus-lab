# Backup and service acceptance evidence

Executed on 2026-12-07 in `lab-test:codex-nixos-hostlab`, an outer Incus **test**
VM running this repository's NixOS `backup-lab` host. All inner `prod` services,
SSH credentials, identities and Borg repositories were synthetic. No production
service, secret, storage or deployment was accessed. The production timer
remains disabled; the lab's configured timers require explicit test triggers.

The host uses ext4-backed loop ZFS pools (`fast` and `bulk`) and nested Incus,
so the tests exercise the actual Incus CLI/API, ZFS, VirtioFS, Borg and systemd
integration. The final fresh provisioning run used the repository's host
configuration directly, without the earlier VM-only credential overlay.
Commands and prerequisites are in [backup-testing.md](backup-testing.md).

## Executed matrix

| Area | Executed evidence |
| --- | --- |
| Discovery and isolation | `hostlab-discovery.sh`: primary-only capture succeeded while an invalid ephemeral production guest stayed running; nested test guests were excluded. Unit/API fixture tests cover missing/duplicate/shared/dependent/wrong-pool mounts, unknown classification, unsupported types and unsafe caching. |
| Placement and stopped state | Real fast/bulk running workloads and fast/fast intentionally stopped workload; stopped state remained unchanged. Both full restores relocated secondary storage from bulk to fast. |
| Container and VM recovery | `hostlab-full-restore.sh` passed for both types after deleting original instances and volumes. SQLite WAL integrity and all 1,000 expected records returned despite an incompatible post-capture schema mutation. |
| Filesystem metadata | Both full restores checked numeric ownership, modes, ACLs, xattrs, hard links, timestamps, sparse files, symlinks, synthetic identity, cross-process locking, mmap/flush and fsync. Root and external data sentinels were absent; external symlink references were preserved. |
| Recovery provenance | Both restores checked capture time, source revision, root image, logical devices, volume properties and excluded dependency references. Snapshot datasets and GUIDs are verified before cleanup. |
| VirtioFS | Default caching rejected SQLite WAL shared mmap with `ENODEV`; metadata caching alone also failed. Exact-device `--allow-mmap` fixed the tested workload without unsafe caching. Wrapper tests verify external/other-instance devices do not receive the opt-in. |
| PostgreSQL | Earlier manual PostgreSQL 17 restore recovered row `A` onto fresh fast/fast volumes while the original database had advanced to `B` on fast/bulk. This was a clean-shutdown restore, not an online snapshot or a general migration guarantee. |
| Capacity and cleanup | `hostlab-cleanup.sh`: off-host-verified snapshots were removed; stopped state was preserved; an excessive free-space threshold prevented any new capture. |
| Capture interruption | `hostlab-crash.sh`: process death before stop, after stop, after each snapshot, before restart and after restart. Ambiguous points were refused and explicitly abandoned; complete points were replayed and cleaned. |
| CLI backend errors | `hostlab-backend-failures.sh`: injected stop error left the app running; injected start error left a complete recoverable snapshot set. Independent services completed and retry recovered the failed service. A discovered second-resolution ID collision was fixed with nanosecond IDs. |
| Upload interruption | `hostlab-upload-interruption.sh`: SIGKILL during a rate-limited SSH upload preserved a running service and replayed the same recovery point. Stable Borg host identity fixed automatic recognition of stale local locks. No automatic lock-breaking command was added. |
| Commit interruption | `hostlab-commit-interruption.sh`: process exit immediately after durable archive commit deliberately left staging mounts. Replay verified the committed archive, removed only matching stale mounts and cleaned snapshots. Local Borg tests also cover commit before journal advancement. |
| Host reboot | `hostlab-reboot.sh`: a changed boot ID and surviving complete journal were verified; replay resumed the original running app, completed upload/cleanup and preserved the intentionally stopped service. |
| Lifecycle coordination | The crash suite rejected concurrent operations, retained the process lock after supervisor death, retained a durable marker after the child exited, rejected an incorrect resolution ID and required explicit reconciliation after a failed command. |
| Repository outage | `hostlab-outage.sh`: stopping the synthetic Borg server caused preflight failure without new journals or guest-state changes. |
| Append-only separation | `borg-ssh-access.sh`: backup key created/extracted archives, preserved all committed segments during attempted compaction, and could not delete the repository. Logical deletion remained possible, as Borg documents. The separate maintenance key checked and compacted successfully. |
| Retention | Encrypted local Borg integration tests exercised historical/deleted services, similarly named series, dry run, 7 daily/4 weekly/12 monthly/3 yearly policy, other-host/project preservation and forged-manifest refusal. The real maintenance oneshot also pruned/compacted over SSH. |
| Deduplication | `hostlab-dedup.sh`: the same random 8 MiB payload in two services grew the repository by 8,641,515 bytes total. Current unique archive bytes were 2,374 and 215,418; repeating the first service used 2,378 unique bytes. These are fixture measurements. |
| Systemd timers | `hostlab-timers.sh`: backup, full verification and separate maintenance timers each triggered their actual credentialed oneshot successfully. Temporary short triggers were removed afterward. Nix assertions check configurable calendars and persistent timers. |
| Reproducible setup | `hostlab-setup.sh` passed from empty synthetic projects and absent credentials, then completed the first unattended backup. Fixed fixture addresses prevent collision with the Borg server; API and IP-filter checks remain enabled. |
| Built NixOS artifacts | `hostlab-reference-images.sh` booted both built images. Missing/wrong markers blocked HTTP; an instance snapshot blocked rebuild; independent volume snapshots allowed rebuild under the lifecycle lock. Root sentinels disappeared while content and synthetic identity survived. |

The tested reference container fingerprint was
`7501330d85fa68f5de2d4838067ef1177ce92a3effda196ec1083ab67efce343`; the VM was
`ee7e1803283d4864b2b2d30e7ecd8ee0d4ed6e14305fd3ab04aa0f0836f705b4`.
The VM fixture uses a 6 GiB root because the generated image exceeds 4 GiB.
The earlier synthetic repository, journals, credentials and selected logs were
preserved under `/root/hostlab-evidence` inside the disposable host before the
fresh setup run. These are test artifacts, not production recovery material.

## Automated checks and scope

The validation suite includes Rust formatting, tests and Clippy, Nix formatting,
statix and deadnix, ShellCheck for every shell test, workflow lint, timer
configuration, guest declarations, exact-device VirtioFS routing, mount guards,
HTTP binding, host networking and host builds. Current-head GitHub results are
available on [PR #7](https://github.com/NicholasBehr/incus-lab/pull/7); review
readiness requires those checks to pass. The manual service-image workflow
exports both reference images with source revision, locked inputs and checksums.

These tests establish the implemented contract and failure behavior. Each new
production workload still needs its own database-version compatibility,
migration/rollback and performance rehearsal. Actual Tailscale enrollment/Serve
with a disposable identity and service-specific tailnet ACLs is separate from
the tested mount, listener and network-policy checks. Production credentials,
repository recovery copies, monitoring and manual deployment remain operator
responsibilities; no existing production services are assumed.
