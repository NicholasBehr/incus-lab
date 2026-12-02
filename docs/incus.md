# Incus workload defaults

`hosts/incus-lab/incus.nix` owns storage pools, restricted projects and their
default profiles. `modules/nixos/networking/incus.nix` owns the shared bridge.
The project names remain `prod` and `testing`; reserve `default` for administration.
Snapshots and backup exports are explicitly allowed in both restricted projects;
storage access is limited to `fast` and `bulk`. Automation should use credentials
restricted to its project.

## Resource budgets

Both default profiles provide 2 CPUs, 2 GiB RAM and a 32 GiB root disk on `fast`.
Override these per instance when a workload needs more. CPU pinning is not used.

| Project | Memory budget | CPU allocation budget | `fast` budget | `bulk` budget |
| --- | --- | --- | --- | --- |
| `prod` | 16 GiB | No project cap | 2 TiB | 8 TiB |
| `testing` | 6 GiB | 8 | 512 GiB | 1 TiB |

Memory and CPU project limits sum configured instance limits, rather than current
usage. Every instance must declare the corresponding limit, directly or through
a profile. Stopped instances still consume these allocation budgets. These limits
do not reserve physical CPUs or RAM. The memory budgets leave roughly 10 GiB for
the host, ZFS ARC and VM overhead; monitor actual host memory pressure.

Per-pool project budgets cover instance volumes, custom volumes and images.
Give custom volumes explicit sizes. These budgets leave initial headroom, but do
not replace monitoring ZFS physical usage, snapshots and the host datasets on
`fast`. Revisit budgets as workloads grow.

Use `fast` for root disks, databases and active application data. Use explicitly
attached `bulk` volumes for large files, media and local backup copies. For example:

```sh
incus storage volume create bulk app-data --project prod size=100GiB
incus storage volume attach bulk app-data app /srv/data --project prod
```

## Snapshots and disposable tests

Production instances default to daily snapshots, including stopped instances,
with a seven-day expiry. Testing has no automatic snapshots; newly created manual
snapshots default to a one-day expiry. Expiry changes do not update old snapshots.
Instance snapshots do not include attached custom volumes: configure those
volumes' snapshot/backup policy separately, and arrange application-consistent
database backups where needed.

Make disposable instances ephemeral explicitly; stopping an ephemeral instance
deletes it. Persistent test environments can omit `--ephemeral`:

```sh
incus launch images:debian/13 scratch --project testing --ephemeral
```

Snapshots and copies on `bulk` remain on the same host. Production needs an
independent backup destination and a restore procedure; no external backup job is
configured here because its destination and credentials are not yet defined.

## Applying to an existing host

Before deploying, inspect project allocations, instance overrides and disk sizes.
Existing allocations must fit the new project budgets. Do not shrink existing
root disks to fit the 32 GiB default; preserve larger sizes with instance overrides.
Profile changes also affect existing instances that inherit them.

Preseed updates declared entities but does not remove stale projects, profiles or
devices. Reconcile existing state before deployment and verify the resulting
project limits and expanded instance configuration afterward. Use the normal
host update procedure; editing these files does not deploy them.

See [Incus project limits](https://linuxcontainers.org/incus/docs/main/reference/projects/#project-limits)
and [snapshot options](https://linuxcontainers.org/incus/docs/main/reference/instance_options/#snapshot-scheduling-and-configuration).
