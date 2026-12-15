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
   sudo service-deploy import prod RUN_ID
   ```
3. Create a new instance, then enroll its credentials from the guest console:
   ```sh
   sudo service-deploy create prod NAME IMAGE
   sudo incus --force-local exec NAME --project prod -- service-enroll enroll tailscale
   ```
   Creation provisions independent volumes, initializes mount identity markers
   and checks application health. Follow the service guide for other credentials.
4. For an existing service, import the next image and inspect its deployment plan:
   ```sh
   sudo service-deploy plan prod NAME IMAGE
   sudo service-deploy rotate prod NAME IMAGE --approve-storage PLAN_APPROVAL
   ```
   The plan shows current/desired volume pools and quotas, free capacity and
   estimated transfer space. Supply its approval token when storage changes;
   omit the flag when storage is unchanged. CPU/RAM/root changes also require
   terminal confirmation, or explicit `--yes-resources` as the final argument.
   Rotation verifies a fresh off-host backup of every owned volume and the
   immutable build image, takes paired local ZFS snapshots, applies approved
   changes, rebuilds the root and checks health under the shared lifecycle lock.
   Quota growth happens in place; pool moves use native ZFS replication.
5. Verify the application, identity and data before cleaning up retained images,
   snapshots or volumes. Active volumes keep `NAME-persist` and
   `NAME-persist-data`; replaced volumes use `NAME-ROLE-retained-OPERATION_ID`.
   Remove only reviewed resources, explicitly through `incus-backup with-lock`.

`IMAGE` accepts a local alias or full fingerprint. These deployment commands
support containers; backup and off-host restore also support VirtioFS VMs.
Use `test` with separate identities and storage for disposable rehearsals.

For local paired root/data rollback, review the selected snapshot set and
explicitly approve replacing current data. Newer writes remain in retained volumes:

```sh
sudo service-deploy plan-rollback prod NAME PRE_UPGRADE_POINT
sudo service-deploy rollback prod NAME PRE_UPGRADE_POINT --approve-data-loss PLAN_APPROVAL
```

For off-host Borg recovery, use `sudo service-deploy restore prod` with separate
recovery credentials; `restore prod NAME ARCHIVE --plan` inspects a specific
recovery point. A failed lifecycle operation blocks further work: inspect and
repair the instance, volumes and journal, then resolve its exact operation ID
with `sudo incus-backup resolve-lifecycle OPERATION_ID`. No failed upgrade
automatically rolls back data or deletes retained resources.

See [deployment](docs/deployment.md), [backup](docs/backup.md) and
[restore](docs/restore.md) for the complete procedures and credential setup.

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
