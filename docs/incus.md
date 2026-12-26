# Incus workload defaults

`modules/nixos/incus-host/default.nix` collects host policy.
`modules/nixos/incus-host/projects.nix` defines pools, project restrictions
and profiles. `modules/nixos/networking/incus.nix` owns the shared bridge.
Use `prod` for production and `test` for disposable infrastructure. Reserve
`default` for administration. Both restricted projects allow snapshots
and backup exports and use `fast` and `bulk`. Restrict each automation
credential to its project.

## Container render access

On the lab, both `prod` and `test` block Incus `gpu` and `pci` devices, including VM
passthrough. Neither default profile attaches a render device. Containers
can opt in through this exact [Incus unix-char device](https://linuxcontainers.org/incus/docs/main/reference/devices_unix_char/).

```yaml
render:
  type: unix-char
  source: /dev/dri/renderD128
  path: /dev/dri/renderD128
  gid: "303"
  mode: "0660"
```

The host keeps its GPU driver. Only grant service processes that need
acceleration membership in the guest's `render` group (GID 303). Any container
in either project can request this mapping. [DRM render nodes](https://docs.kernel.org/gpu/drm-uapi.html#render-nodes)
exclude display control but allow other GPU work alongside video processing.
Workloads share the driver and can contend for GPU time.

Incus 7.7 normally allows or blocks all character devices. The host's
[policy patch](../modules/nixos/incus-render-only.patch) adds
`restricted.devices.unix-char=render-only`. It checks the complete device
definition on profiles and instances. Other paths, major/minor overrides
and extra options are rejected. Incus resolves the required device on the
host at container start. Verify that `/sys/class/drm/renderD128/device/vendor`
is `0x8086` before enabling Intel Quick Sync and after changing hardware.
The policy selects a path and cannot guarantee which GPU owns it.

On Incus upgrades, run `checks.x86_64-linux.incus-management` with the
patched daemon. Before reverting to an unpatched daemon, remove all render
mappings and reset the project setting to `block` in both projects. Never
substitute unrestricted `unix-char` access.

## Host shutdown

The host gives each running guest up to 180 seconds to shut down cleanly.
Guests that finish sooner release their slot immediately. This covers containers
and VMs in both projects. A stuck guest can delay a reboot and Incus can still
force it off at the deadline. Explicit stops for deployment and backup keep
their own timeouts.

Incus 7.7 blocks `boot.host_shutdown_timeout` on both instances and profiles in
restricted projects. Keep low-level configuration blocked. The host package
applies [a small patch](../modules/nixos/incus-host-shutdown.patch) to the
server shutdown default. The fallback does not appear in expanded instance
configuration. On Incus upgrades, review `instanceShutdown` and test a disposable
guest that takes longer than 30 seconds to exit.

The reboot into the new host generation still shuts down with the previous
daemon. Follow the [host update procedure](host-operations.md) and arrange
graceful guest shutdown first. After a subsequent shutdown, check the previous
host journal for forced stops with
`journalctl -b -1 -u incus.service -u incus-startup.service`.
If a guest repeatedly hits the deadline, capture its shutdown journal from
outside the guest during planned maintenance. A missing previous boot in the
guest journal cannot identify which unit was slow.

## Resource budgets

Both default profiles provide 2 CPUs, 2 GiB RAM and a 32 GiB root disk on `fast`.
Override these per instance when a workload needs more. CPU pinning is not used.
Both projects permit nesting, but both default profiles explicitly disable it.
Set `security.nesting=true` on an individual instance only when it needs nested
containers or KVM. This is required for a VM used as a NixOS image builder.

| Project | Memory budget | CPU allocation budget | `fast` budget | `bulk` budget |
| --- | --- | --- | --- | --- |
| `prod` | 32 GiB | No project cap | 2,560 GiB | 8 TiB |
| `test` | 12 GiB | 8 | 512 GiB | 1 TiB |

Memory and CPU project limits sum configured instance limits, rather than current
usage. Every instance must declare the corresponding limit, directly or through
a profile. Stopped instances still consume these allocation budgets. These limits
do not reserve physical CPUs or RAM. The five application guests use 24 GiB.
[Kafka](kafka.md) brings production to 26 GiB. The 32 GiB production cap
leaves 6 GiB of admission space. Together the projects allow 44 GiB on
a 32 GiB host before host, ARC and VM overhead. Check MemAvailable, memory
pressure and swap activity before provisioning. Avoid overlapping heavy
test workloads with indexing or backups.

The host uses zstd-compressed zram at priority 100 with an 8 GiB logical
cap. Actual RAM savings depend on compression. Verify with `zramctl` and
`swapon --show` after boot.

Both projects have aggregate disk limits. Check `incus project show prod`
and project usage before activating the caps, especially on hosts with
retained volumes. Each configured volume counts at its full size. In-place
upgrades leave that total unchanged. Explicit restores may require temporary
additional quota to keep the original data intact.

Before an isolated upgrade, each affected pool must have 20% free plus
a write allowance per volume and step of 5% of the live logical data
or 64 MiB, whichever is larger. The scheduler checks the combined batch
and rechecks before each trial. Each filesystem's available bytes must
also cover its allowance. These estimates cannot reserve space
or predict a database rewrite. Monitor actual pool usage, especially
when retaining shutdown snapshots. For [recovery](restore.md) also allow memory
quota for the stopped original and its replacement.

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

Neither project schedules instance snapshots. Service roots are disposable;
automatic instance snapshots add no consistent recovery point for independent
persistent volumes and would block `incus rebuild`. A manually created instance
snapshot must be reviewed and removed before rebuilding.
Instance snapshots do not include attached custom volumes. They are not a
service backup. The implemented [backup runner](backup.md) stops an instance
gracefully, snapshots its owned persistence as one recovery point, and resumes
an originally running instance before upload. Enroll Borg credentials and verify a restore before relying on backups.
`incus rebuild` requires an instance without instance snapshots. Independent
custom-volume snapshots do not block it. See the
[production upgrade policy](deployment.md#rotate-the-root).

Make disposable instances ephemeral explicitly; stopping an ephemeral instance
deletes it. Persistent test environments can omit `--ephemeral`:

```sh
incus launch images:debian/13 scratch --project test --ephemeral
```

For agents on a Mac, use a separate client certificate restricted on the server
to the `test` project. Agents do not need production read access. Production
inspection and image promotion are manual operator actions; the unattended
backup runner uses the host's local Incus socket. Issue a token on the host:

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

Snapshots and copies on `bulk` remain on the same host. The [off-host backup
runner](backup.md) and [restore CLI](restore.md) cover eligible production
service volumes.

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
