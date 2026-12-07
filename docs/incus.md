# Incus workload defaults

`hosts/incus-lab/incus.nix` owns storage pools, restricted projects and their
default profiles. `modules/nixos/networking/incus.nix` owns the shared bridge.
The project names are `prod` and `test`; reserve `default` for administration.
Snapshots and backup exports are explicitly allowed in both restricted projects;
storage access is limited to `fast` and `bulk`. Automation should use credentials
restricted to its project.

## Resource budgets

Both default profiles provide 2 CPUs, 2 GiB RAM and a 32 GiB root disk on `fast`.
Override these per instance when a workload needs more. CPU pinning is not used.
Both projects permit nesting, but both default profiles explicitly disable it.
Set `security.nesting=true` on an individual instance only when it needs nested
containers or KVM. This is required for a VM used as a NixOS image builder.

| Project | Memory budget | CPU allocation budget | `fast` budget | `bulk` budget |
| --- | --- | --- | --- | --- |
| `prod` | 16 GiB | No project cap | 2 TiB | 8 TiB |
| `test` | 6 GiB | 8 | 512 GiB | 1 TiB |

Memory and CPU project limits sum configured instance limits, rather than current
usage. Every instance must declare the corresponding limit, directly or through
a profile. Stopped instances still consume these allocation budgets. These limits
do not reserve physical CPUs or RAM. The memory budgets leave roughly 10 GiB for
the host, ZFS ARC and VM overhead; monitor actual host memory pressure.

Per-pool project budgets cover instance volumes, custom volumes and images.
Give custom volumes explicit sizes. These budgets leave initial headroom, but do
not replace monitoring ZFS physical usage, snapshots and the host datasets on
`fast`. Revisit budgets as workloads grow.

Use `fast` for root disks and each production service's required `/persist`
filesystem volume. An optional, service-owned `/persist-data` volume may live
on `fast` or `bulk`. Large shared libraries and other data owned outside the
service belong on separate external storage, normally mounted at `/data`, and
are excluded from service backup. For example, create a service-owned secondary
volume on `bulk` with an explicit size:

```sh
incus storage volume create bulk app-persist-data --project prod size=100GiB
incus storage volume attach bulk app-persist-data app /persist-data --project prod
```

First create and attach the mandatory `app-persist` filesystem volume on
`fast` at `/persist`; the example only shows the optional secondary volume.
Use independent custom volumes for production so instance deletion never deletes
service data. Disposable test instances may instead attach dependent volumes to
have Incus remove their storage with the instance; see the
[service contract](service-contract.md).
For VMs, set `io.bus=virtiofs` explicitly on persistent disk devices. See the
[service contract](service-contract.md) before provisioning.

## Snapshots and disposable tests

Production instances currently default to daily root/instance snapshots,
including stopped instances, with a seven-day expiry. This is a legacy local
root rollback policy, not a consistent service backup. The target for services
with proven persistence backup and restore is to disable this schedule through
a reviewed migration so `incus rebuild` can be used. The `test` project has no
automatic snapshots; newly created manual snapshots default to a one-day
expiry. Expiry changes do not update old snapshots.
Instance snapshots do not include attached custom volumes. They are not a
service backup. The planned production backup service will stop an instance
gracefully, snapshot its owned persistent volumes as one recovery point, then
restart it before upload. It is not yet implemented; arrange an independently
verified backup before placing irreplaceable data in production.
`incus rebuild` requires an instance without snapshots; the current production
root snapshot schedule therefore needs an explicit per-service migration before
rebuild becomes the normal upgrade path. See the
[production upgrade policy](service-contract.md#production-upgrade-and-root-rotation).

Make disposable instances ephemeral explicitly; stopping an ephemeral instance
deletes it. Persistent test environments can omit `--ephemeral`:

```sh
incus launch images:debian/13 scratch --project test --ephemeral
```

For agents on a Mac, use a separate client certificate restricted on the server
to the `test` project. Issue a token on the host:

```sh
sudo incus config trust add mac-agents --restricted --projects test
```

On the Mac, generate a dedicated certificate, then add the remote using the
full tailnet URL **including port 443**. Enter the token at the prompt, not in
the command line:

```sh
(umask 077; incus remote generate-certificate \
  --tls-cert ~/.config/incus/agent-test.crt \
  --tls-key ~/.config/incus/agent-test.key)
incus remote add lab-test https://incus-lab.<tailnet>.ts.net:443 \
  --project test \
  --tls-cert ~/.config/incus/agent-test.crt \
  --tls-key ~/.config/incus/agent-test.key
```

The Incus CLI otherwise assumes port 8443, which the tailnet policy blocks.
`--project test` selects the default project but does not restrict access; the
server-side certificate restriction does. Keep the local default remote
unchanged and use `lab-test:` in agent commands. Verify the client sees only
`test` and receives a permission error when reading `prod`.

For an end-to-end agent smoke test, launch a disposable VM, run a command in
it, and stop it. Stopping an ephemeral VM removes it:

```sh
incus project list lab-test:
incus project show lab-test:prod # Expected: permission denied
incus launch images:debian/13 lab-test:agent-smoke --vm --ephemeral
incus exec lab-test:agent-smoke -- uname -s
incus stop lab-test:agent-smoke
incus list lab-test: # Expected: empty
```

An agent running in a restricted shell may need network permission to reach
the tailnet. That shell permission is separate from the Incus project
restriction.

Snapshots and copies on `bulk` remain on the same host. No external backup job
or restore automation is configured yet. The [service contract](service-contract.md)
defines the intended production backup boundary.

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
