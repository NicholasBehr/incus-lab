# incus-lab

NixOS Incus host with ZFS storage, replaceable guest roots, Tailscale access and
encrypted off-host service backups. Operators manage production in `prod`.
Agents use credentials restricted to `test`.

## Operator guides

| Task | Guide |
| --- | --- |
| Review automatic updates or change the host generation | [Guarded host updates](docs/host-lifecycle.md) |
| Install or reinstall the physical host | [Installation, including Secure Boot and the KVM-to-SSH handoff](docs/installation.md) |
| Rehearse the standalone Dutch exit node | [Gateway installer and lab results](docs/gateway.md) |
| Update or recover the host, or check HDD standby | [Bare-metal host operations](docs/host-operations.md) |
| Manage access and storage | [Tailscale and Incus client access](docs/tailscale.md), [network boundaries](docs/networking.md), [Incus projects and pools](docs/incus.md), [Nix store maintenance](docs/nix-maintenance.md) |
| Build, import or rotate a service | [Guest deployment](docs/deployment.md) |
| Enroll or maintain an application | [T3 Code](docs/t3code.md), [Immich](docs/immich.md), [Jellyfin](docs/jellyfin.md), [Paperless-ngx](docs/paperless.md), [Nextcloud](docs/nextcloud.md), [Home Assistant](docs/home-assistant.md), [Kafka](docs/kafka.md) |
| Back up and recover services | [Service backups](docs/backup.md), [paired root and data recovery](docs/restore.md), [rebuild after host loss](docs/backup-host-recovery.md) |
| Test changes with disposable infrastructure | [Test guide](tests/README.md), [Incus/ZFS/Borg lab](docs/backup-testing.md), [offline host VM](docs/vm-testing.md) |

## Command reference

| CLI | Runs on | Responsibility |
| --- | --- | --- |
| [`backup`](docs/backup-console.md) | Host or workstation | Run host jobs from either terminal. Start enrollment, review, rotation, compaction and recovery on the workstation. |
| [`deploy`](docs/deploy-console.md) | Host or workstation | Inspect releases, provision services, configure credentials, upgrade and retire instances. |
| `deploy-guest` | Host | Import build images and create, upgrade or retire live services. |
| `backup-guests` | Host | Capture, inspect, verify and expire recovery points. Restore a service from local ZFS or Borg. Coordinate lifecycle locks and interrupted operations. |
| `backup-admin` | Workstation | Authorize restricted writers, escrow recovery material and review signed inventories. |
| `enroll-service` | Host or guest | Enroll and check the credentials declared for that machine. |
| `guest-state` | Guest | Validate guest identity and persistence, initialize new volumes during provisioning and prepare the hostname. |

Run `deploy-guest` and `backup-guests` as root on the Incus host. Run guest
`enroll-service` commands as root in the instance's Incus UI terminal. Host
credentials use `sudo enroll-service` in the host's own terminal. For Borg,
follow the [supervised cutover](docs/backup-rollout.md) and use
`nix run path:.#backup -- enroll NAME` on the workstation. Credential names are declared per service. `enroll-service list`
shows which are available.

### deploy-guest

Manage the live service and its root image. Use `deploy-guest remove` to
retire a service while preserving its off-host recovery points. Use
`backup-guests remove` to delete backup history while leaving the live service alone.

| Command | Purpose |
| --- | --- |
| `sync prod` | Import missing verified CI releases and update the latest aliases. |
| `import PROJECT RUN_ID [SERVICE]` | Verify one main build and print its latest alias or historical fingerprint. |
| `create PROJECT NAME IMAGE` | Provision an instance and its declared persistence, initialize volume markers, and check health. |
| `remove PROJECT NAME` | Show owned local resources and ask yes/no; production removal gracefully stops the guest, verifies a final off-host backup and its exact build image, then removes the guest, owned volumes and identified local history. `--yes-data-loss` explicitly approves noninteractive deletion. |
| `upgrade PROJECT NAME IMAGE` | Upgrade to a newer verified release; display resource/storage changes and capacity, and ask yes/no when changes apply. `--yes-resources` explicitly approves noninteractive changes. |

`PROJECT` is `prod` or `test`; `IMAGE` is a local alias or full fingerprint.

### enroll-service

| Command | Purpose |
| --- | --- |
| `list` | List the credentials declared for this service. |
| `status [CREDENTIAL]` | Check enrollment for all declared credentials or one selected credential. |
| `enroll CREDENTIAL` | Interactively enroll or complete enrollment, then verify it. |

### guest-state

Installed only inside guests. Startup uses `prepare`; persistence-sensitive units
run a fresh read-only `status` check at every start. The host uses its normal
NixOS boot identity and persistence configuration.

| Command | Purpose |
| --- | --- |
| `identity` | Read-only: resolve the Incus/static project and service name as JSON, including before initialization. |
| `status` | Read-only: validate identity, all declared persistence mounts and markers, and the prepared hostname. |
| `prepare` | Validate existing persistence and establish the runtime hostname. Never adopt uninitialized storage. |
| `prepare --initialize` | Explicit provisioning: preflight every declared empty volume, create identity markers, and prepare the guest. `deploy-guest create` handles this automatically. |

The shared `modules/nixos/service-tailscale.nix` module serves host and guests.
It selects the Tailscale package once for the daemon, enrollment, activation and
Serve; version upgrades follow the pinned nixpkgs input in `flake.lock`, or a
package override in that module. It activates an existing identity without
interfering with pending login/device approval. Serve checks `enroll-service status tailscale`; guests additionally check `guest-state status`. Missing
unrelated credentials do not block Serve. The daemon remains available for
interactive enrollment. Each service declares its tag, state path and HTTPS
routes; the module owns the shared startup units.

### backup-guests

Manage recovery points, verify backups and restore services. Capture and
repository maintenance target production. Only `restore` takes an explicit
`PROJECT`. Use `prod` for local ZFS or Borg recovery and `test` for local
recovery of disposable guests. `POINT` is a local snapshot or Borg archive name.
For an enrolled service, `backup restore NAME` reads its bound repository with
the restricted writer. The unscoped Borg picker requires separate operator
credentials. See [paired recovery](docs/restore.md).

| Command | Purpose |
| --- | --- |
| `run [NAME]` | Preview discovered services, volumes, pool capacity, contract violations and pending captures; ask yes/no, then back up all production services or one named service. `--plan` inspects without running; `--yes` approves unattended execution. |
| `restore PROJECT [NAME [POINT]]` | Select local ZFS or Borg recovery, including reconstruction after deletion; inspect changes and confirm yes/no. `--list` prints the combined overview; `--plan` inspects a specific point; `--yes-data-loss` explicitly approves noninteractive recovery. Only the original root fingerprint is accepted. |
| `history [NAME]` | List historical Borg recovery points, including removed services and source hosts, and check manifests and image references. `--verify` checks actual archived data and referenced images; `--json` provides structured output. Plain listing does not claim data verification. |
| `prune [NAME]` | Preview Borg retention and matching managed local snapshot cleanup, then ask yes/no. `--plan` inspects without deletion; `--yes` approves unattended maintenance. Selection is this host's history, including removed services. |
| `remove NAME` | Preview and confirm removal of this host's service history and images no remaining recovery point references. `--yes-data-loss` approves noninteractive deletion. Later compaction reclaims storage; guest data and future backups remain enabled. |
| `verify` | Verify the whole encrypted Borg repository without repair; also used by the scheduled verification unit. |
| `recovery-export` | Display the enrolled Borg recovery record in a private, unrecorded host terminal for independent storage; does not restore guest data. |

`run` and `prune` require a terminal unless `--plan` or `--yes` is supplied.
Their systemd units explicitly use `--yes`; the targeted template runs
`run NAME --yes`. For local ZFS and Borg recovery together, use
`backup-guests restore prod --list` or its interactive picker.

Advanced maintenance and interruption recovery:

| Command | Purpose |
| --- | --- |
| `compact` | Reclaim logically deleted segments using explicitly supplied full-access maintenance credentials; normally scheduled at BorgBase. |
| `abandon-capture NAME POINT` | Abandon an inspected incomplete production capture; safely resume an originally running guest and preserve partial snapshots for inspection. |
| `with-lock -- COMMAND [ARGS...]` | Run a reviewed lifecycle operation synchronously under the shared lock. `--require-backup NAME UNIX_NANOSECONDS` requires a fresh verified backup; `--backup-stopped NAME` captures a stopped service before removal. |
| `resolve-lifecycle ID` | Acknowledge an inspected, reconciled failed operation. Clears its block; does not repair or roll back the service. |

## Maintaining the repository

[AGENTS.md](AGENTS.md) defines the service rules. The
[service contract](docs/service-contract.md) explains how to add a guest and use
the shared persistence and credential modules. Guest definitions live under
`guests/<name>/`; `examples/` contains minimal container and VM fixtures.
`hosts/` composes host configuration, `modules/nixos/` supplies reusable modules,
and `packages/` contains the Rust backup, enrollment and deployment tools.

The flake exposes `incus-lab` for bare metal and `incus-lab-vm` for workshop
use. Both share [host policy](modules/nixos/incus-host/default.nix). The
[VM configuration](hosts/incus-lab/vm.nix) overrides virtual hardware and
disables off-host backups.

**[CI](tests/README.md)** reuses matching check outputs from successful main builds and requires a [service version bump](docs/deployment.md#build-import-and-create)
when a guest image, metadata or deployment definition changes. On `main` it builds
the bumped guests. The host imports verified releases every five minutes.
Creation and rotation remain operator actions. Update [dependency pins](docs/dependencies.md) through review.

Use `nix develop` for the pinned tooling and `nix fmt` for formatting. Run
the [relevant checks](tests/README.md) on an x86_64-linux builder. On the
4 GiB T3 guest, evaluate and run checks individually and sequentially as
described in [AGENTS.md](AGENTS.md).
