# incus-lab

The flake exposes `incus-lab` for bare metal and `incus-lab-vm` for its VM
workshop implementation. Both share host policy from
`hosts/incus-lab/core.nix`; the VM target applies virtual disk and boot-device
overrides from `hosts/incus-lab/vm.nix` and disables off-host backups. Use it to
workshop host changes without changing the established bare-metal target.

NixOS Incus host with ZFS storage, replaceable guest roots, Tailscale access and
service persistence backups. Production operations are performed by the operator;
agents receive Incus credentials restricted to `test`.

## Service deployment flow

1. Declare the guest and its `guests/<kind>/deployment.nix`: root/resources,
   health checks, mandatory `/persist` on `fast`, and optional `/persist-data`
   on `fast` or `bulk`, each with its own quota. Merge the revision to `main`.
2. Run **Build guest** for that service on `main`. On the Incus host, import
   its GitHub Actions run ID; the CLI verifies provenance and checksums and
   prints a local image alias:
   ```sh
   sudo deploy-guest import prod RUN_ID
   ```
3. Create a new instance on the Incus host:
   ```sh
   sudo deploy-guest create prod NAME IMAGE
   ```
   Creation provisions independent volumes, initializes mount identity markers
   and checks application health. In the Incus UI, select project `prod`, open
   the instance's **Terminal** as root, then check and enroll its credentials:
   ```sh
   enroll-service list
   enroll-service status
   enroll-service enroll tailscale
   enroll-service status
   ```
   Enroll the other credentials listed by the service, such as `codex`, `github`
   or `incus-test` for T3. Enter credentials at the interactive prompts.
   Use this terminal to test enrollment and service health after deployment or
   rotation. As an alternative from the host, run
   `sudo incus --force-local exec NAME --project prod -- /run/current-system/sw/bin/bash -l`,
   or execute a specific command with
   `sudo incus --force-local exec NAME --project prod -- /run/current-system/sw/bin/enroll-service status`.
4. For an existing service, import the next image and rotate:
   ```sh
   sudo deploy-guest rotate prod NAME IMAGE
   ```
   If storage or CPU/RAM/root settings change, the command prints the proposed
   changes, pool capacity and transfer estimates, then asks one yes/no question.
   Declining stops before backup or mutation. `--yes-resources` explicitly
   approves the displayed changes for noninteractive rotation.
   Rotation verifies a fresh off-host backup of every owned volume and the
   immutable build image, takes paired local ZFS snapshots, applies approved
   changes, rebuilds the root and checks health under the shared lifecycle lock.
   Quota growth happens in place; pool moves use native ZFS replication.
5. Verify the application, identity and data before cleaning up retained images,
   snapshots or volumes. Active volumes keep `NAME-persist` and
   `NAME-persist-data`; local replacements use `NAME-ROLE-retained-OPERATION_ID`.
   Borg recovery groups old volumes under its fenced retained instance name.
   Remove only reviewed resources, explicitly through `backup-guests with-lock`.

`IMAGE` accepts a local alias or full fingerprint. These deployment commands
support containers; backup and off-host restore also support VirtioFS VMs.
Use `test` with separate identities and storage for disposable rehearsals.

Use one recovery command for local ZFS snapshots or Borg archives, including
rebuilding a deleted service. Supply separate Borg recovery credentials to include
off-host points. List all points or select a service and recovery point interactively:

```sh
sudo deploy-guest recover prod --list
sudo deploy-guest recover prod NAME
sudo deploy-guest recover prod NAME POINT
```

The overview combines local and Borg points, newest first, with source, time,
revision and root image. Detached/incomplete local sets show their locations for
inspection. Recovery displays root/storage changes, available pool space and a
data-loss warning, then asks one yes/no question. Newer state is retained;
`--yes-data-loss` explicitly approves noninteractive recovery. `--plan` inspects
a specific point without mutation; `--replacement-image FINGERPRINT` applies to
Borg recovery with verified matching provenance.

A failed lifecycle operation blocks further work: inspect and repair the instance,
volumes and journal, then resolve its exact operation ID with
`sudo backup-guests resolve-lifecycle OPERATION_ID`. No failed upgrade automatically
rolls back data. `backup-guests prune --plan` previews Borg and local snapshot
retention; `prune` removes managed snapshots whose paired backup is no longer
retained in Borg. ZFS holds/clone dependencies are reported and preserved.
Retention applies independently to every historical service in Borg, including
removed guests. Removing a guest preserves its off-host recovery history;
local snapshots are a cache of the recovery points still retained in Borg.
Retained volume heads and root images still require reviewed cleanup.

See [deployment](docs/deployment.md), [backup](docs/backup.md) and
[restore](docs/restore.md) for the complete procedures and credential setup.

## Command reference

Run `deploy-guest` and `backup-guests` as root on the Incus host. Run guest
`enroll-service` commands as root in the instance's Incus UI terminal. Host
credentials, including Borg enrollment, use `sudo enroll-service` in the host's
own terminal. Credential names are declared per service; `enroll-service list`
shows which are available.

### deploy-guest

| Command | Purpose |
| --- | --- |
| `import PROJECT RUN_ID` | Verify a successful main build, import its image, and print its local alias. |
| `create PROJECT NAME IMAGE` | Provision an instance and its declared persistence, initialize volume markers, and check health. |
| `remove PROJECT NAME` | Show owned local resources and ask yes/no; production removal gracefully stops the guest, verifies a final off-host backup and its exact build image, then removes the guest, owned volumes and identified local history. `--yes-data-loss` explicitly approves noninteractive deletion. |
| `rotate PROJECT NAME IMAGE` | Replace the root; display resource/storage changes and capacity, and ask yes/no when changes apply. `--yes-resources` explicitly approves noninteractive changes. |
| `recover PROJECT [NAME [POINT]]` | Select local ZFS or Borg recovery, including reconstruction after deletion; inspect changes and confirm yes/no. `--list` prints the combined overview; `--plan` inspects a specific point; `--yes-data-loss` explicitly approves noninteractive recovery. `--replacement-image FINGERPRINT` supports a compatible image for Borg recovery. |

`PROJECT` is `prod` or `test`; `IMAGE` is a local alias or full fingerprint.
`POINT` is a local recovery snapshot name or Borg archive name. The recovery
procedure explains image compatibility and data-loss handling; it does not silently adopt a new root.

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

All service operations in `backup-guests` target **production (`prod`) only**.
There is no project argument. The host's configured append-only credentials are
used automatically unless an explicit Borg environment is supplied. Recovery
export and full-access compaction retain their separate credential boundaries.
`deploy-guest` still takes `PROJECT` because it also manages disposable `test` guests.

| Command | Purpose |
| --- | --- |
| `run [NAME]` | Preview discovered services, volumes, pool capacity, contract violations and pending captures; ask yes/no, then back up all production services or one named service. `--plan` inspects without running; `--yes` approves unattended execution. |
| `history [NAME]` | List historical Borg recovery points, including removed services and source hosts, and check manifests and image references. `--verify` checks actual archived data and referenced images; `--json` provides structured output. Plain listing does not claim data verification. |
| `prune [NAME]` | Preview Borg retention and matching managed local snapshot cleanup, then ask yes/no. `--plan` inspects without deletion; `--yes` approves unattended maintenance. Selection is this host's history, including removed services. |
| `remove NAME` | Preview and confirm removal of this host's service history and images no remaining recovery point references. `--yes-data-loss` approves noninteractive deletion. Later compaction reclaims storage; guest data and future backups remain enabled. |
| `verify` | Verify the whole encrypted Borg repository without repair; also used by the scheduled verification unit. |
| `recovery-export` | Display the enrolled Borg recovery record in a private, unrecorded host terminal for independent storage; does not restore guest data. |

`run` and `prune` require a terminal unless `--plan` or `--yes` is supplied.
Their systemd units explicitly use `--yes`; the targeted template runs
`run NAME --yes`. For local ZFS and Borg recovery together, use
`deploy-guest recover prod --list` or its interactive picker.

Advanced maintenance and interruption recovery:

| Command | Purpose |
| --- | --- |
| `compact` | Reclaim logically deleted segments using explicitly supplied full-access maintenance credentials; normally scheduled at BorgBase. |
| `abandon-capture NAME POINT` | Abandon an inspected incomplete production capture; safely resume an originally running guest and preserve partial snapshots for inspection. |
| `with-lock -- COMMAND [ARGS...]` | Run a reviewed lifecycle operation synchronously under the shared lock. `--require-backup NAME UNIX_NANOSECONDS` requires a fresh verified backup; `--backup-stopped NAME` captures a stopped service before removal. |
| `resolve-lifecycle ID` | Acknowledge an inspected, reconciled failed operation. Clears its block; does not repair or roll back the service. |

## Operator guides

- [Install the host](docs/installation.md), [Secure Boot](docs/secure-boot.md),
  [host updates](docs/updates.md) and [host recovery](docs/recovery.md).
- [Build, deploy and rotate a guest](docs/deployment.md).
- [T3 Code](docs/t3code.md): configuration, enrollment and current limitations.
- [Paperless-ngx](docs/paperless.md): document processing, storage and upgrades.
- [Home Assistant](docs/home-assistant.md): ZHA, mobile app, radio access and recovery.
- [Service backups](docs/backup.md) and [restore](docs/restore.md).
- [Nix garbage collection and disk usage](docs/nix-maintenance.md).
- [Incus pools and projects](docs/incus.md), [network boundaries](docs/networking.md),
  [Tailscale policy](docs/tailscale.md) and [HDD standby](docs/hdd-spindown.md).

## Maintaining the repository

[AGENTS.md](AGENTS.md) defines the service rules. The
[service contract](docs/service-contract.md) explains how to add a guest and use
the shared persistence and credential modules. Guest definitions live under
`guests/<name>/`; `examples/` contains minimal container and VM fixtures.
`hosts/` composes host configuration, `modules/nixos/` supplies reusable modules,
and `packages/` contains the Rust backup, enrollment and deployment tools.

There are two GitHub workflows: **CI** runs on pull requests and pushes to `main`;
**Build guest** is manually dispatched on `main` and exports an importable,
checksummed guest image. Neither workflow deploys. Dependency updates are
reviewed changes to `flake.lock` and the [shared dependency pins](docs/dependencies.md);
there is no scheduled update bot.

```sh
nix develop
nix fmt
nix flake check --no-update-lock-file --print-build-logs
```

Use a Linux builder for the x86_64-linux checks. See the
[test guide](tests/README.md) for regression coverage and the separate disposable
Incus/ZFS/Borg release rehearsal. Production backups remain disabled in the host
configuration until the operator configures credentials and enables them.
