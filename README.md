# incus-lab

The flake exposes `incus-lab` for bare metal and `incus-lab-vm` for its VM
workshop implementation. Both share host policy from
`hosts/incus-lab/core.nix`; the VM target applies virtual disk and boot-device
overrides from `hosts/incus-lab/vm.nix` and disables off-host backups. Use it to
workshop host changes without changing the established bare-metal target.

NixOS Incus host with ZFS storage, replaceable guest roots, Tailscale access and
service persistence backups. Production operations are performed by the operator;
agents receive Incus credentials restricted to `test`.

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
