# Adding and maintaining services

[AGENTS.md](../AGENTS.md) is the normative contract. Use
[deployment](deployment.md) for artifact import and rotation,
[backup](backup.md) for host configuration and [restore](restore.md) for recovery.

## Guest definition

Place each service in `guests/<name>/default.nix`; keep package expressions beside
it when they are pure Nix. Shared Rust tools belong in `packages/`. Register one
configuration and its image/metadata outputs in the flake. Rehearse that same
artifact with separate test volumes and credentials. For reusable images, enable
`incusGuestPersistence.identityFromIncus`, leave project/name and enrollment
project/service null, and set `user.service.project` on each Incus instance.
The runtime reads the Incus metadata hostname and explicitly accepts only `prod`
or `test`; the operator must match that declaration to the actual project.
Static reference fixtures can still declare their identity in Nix.
Add the guest to the fixed choice list and output mapping in `build-guest.yml`.

Import `modules/nixos/guest-persistence.nix`, declare the project, name, instance
type and all services needing persistence in `guardedServices`. Import
`modules/nixos/service-tailscale.nix`, declare its tag/state path/Serve routes,
and declare additional credentials through `serviceEnrollment`. The shared
module is used on the host too; `guest-state` remains guest-only.
The reference container and VM under `examples/` show the minimum composition;
T3 demonstrates impermanence mappings and packaged skills.

## Persistence

| Resource | Required convention |
| --- | --- |
| Production instance | `prod/<name>`, non-ephemeral, replaceable root |
| Primary custom volume | `fast/<name>-persist`, filesystem, mounted at `/persist` |
| Optional secondary | `fast` or `bulk`, `<name>-persist-data`, mounted at `/persist-data` |
| Marker in each volume | `.incus-service-volume`: `PROJECT:NAME:ROLE:NAME-ROLE` |
| External data | `/data` or another declared mount; independently protected |

Volumes are exclusive and independent of production instance deletion. No block
or ZFS block-mode persistence. `lib.mkServiceDevices` generates canonical devices;
it does not create or inspect them. A test may use `dependent=true` for disposable
storage, but persistence/rebuild tests need non-ephemeral guests and independent
volumes. Stopping an ephemeral instance deletes it.

The mount guard checks the actual mount, marker and VM filesystem type. The marker
catches accidental attachment errors; it is not authentication. Host lifecycle
preflight must also verify expanded devices, source volumes, pools and exclusivity.
Preserve numeric service UIDs/GIDs. Map only authoritative state; keep caches,
packaged skills and release configuration on the replaceable root. Do not persist
an entire home to preserve a few application directories.

## Credential enrollment

Hosts and guests bundle the shared Rust `enroll-service` command through
`services.serviceEnrollment`. Declare provider kind, executable, persistent state
directory, UID/GID, home and non-secret scope settings. For guests, the declaration
must match the guarded service identity. Hosts declare `instanceType = "host"`, a hostname,
and a `/persist` filesystem with `neededForBoot`; the CLI validates its real mount
source instead of a guest marker. Every state directory must be on `/persist`,
either directly or beneath a persisted bind mount. Use `user` for an existing
account with dynamically allocated IDs, or explicit `uid`/`gid` for service users.
`gitCredentialHelper` configures HTTPS Git to use the current system's `gh`;
its state directory must be `HOME/.config/gh`. Host Tailscale declarations explicitly
preserve SSH, DNS and netfilter policy; guest defaults keep SSH disabled.
Never include credentials in Nix, images, arguments or logs.

For runtime identity, `guest-state prepare` validates mounts and markers and
sets the hostname before startup. `identity` displays the resolved name/project;
the shared Tailscale module activates an enrolled identity using that name and the
declared tag. `prepare --initialize` creates markers only on correctly mounted guest volumes containing
no files or links; empty bootstrap directories are allowed.
The guest API supplies only local metadata; it requires no host management
credential and is hidden from the T3 service namespace.

The operator invokes `enroll-service list`, `status`, or `enroll NAME` locally
on the host or through a host-local guest console. Enrollment requires a terminal
and runs the provider's native login as the declared account. It validates the volume, directory owner
and privacy before login, then checks provider status. Existing valid credentials
are retained. Client-managed state persists; the CLI and declaration rotate with
the root. The CLI has no daemon, listener or privilege grant for agents.

Providers currently cover Tailscale, Codex, GitHub CLI and Incus. The Incus
certificate must be restricted by the server to `test`; selecting a default
project is insufficient. Verification requires access to `test` and explicit
denial of `prod` and `default`. Revocation and server-side permissions remain
operator tasks. Add providers only when needed, with disposable login and root
rotation coverage. Static secret files may use systemd credentials where supported.
The host's Borg provider generates a persistent passphrase and an append-only SSH
key. `backup-guests recovery-export` lets the operator copy the passphrase and
Borg key export to 1Password in a private terminal after repository creation.
Full-access recovery/maintenance credentials stay separate. SSH keys
can be reissued through the provider account. This is a local handoff, not
automatic escrow or proof of recovery.
The backup repository and pinned server host key are configured separately.

## Deployment definition

For `deploy-guest`, add a standalone, data-only `guests/<kind>/deployment.nix`
using T3's schema. The CLI reads it from the imported image's exact Git revision
and evaluates it in restricted mode. Declare sizing, profile, nesting and health
checks as argv arrays. Declare `volumes.persist = { pool = "fast"; size = "32GiB"; };`
and optional `volumes.persist-data` with its own `pool` (`fast` or `bulk`) and
`size`. Deployment supports containers with either canonical layout; arbitrary
mounts and changes to the set of roles fail closed. Keep lifecycle behavior in
the shared Rust package, not service-specific host shell scripts. Rotation
prints storage changes and capacity, then asks for approval in the same command. Every owned volume belongs
to the same pre-upgrade snapshot/recovery set and off-host backup.

Schema 2 requires a `backup` declaration. Declare `mode = "scheduled"` with
distinct `windows` drawn from `night`, `morning`, `afternoon` and `evening`,
or `mode = "manual"` with an empty list. Set a nonempty Borg retention policy
using `last`, `within`, `daily`, `weekly`, `monthly` or `yearly`. Manual mode
preserves mandatory lifecycle backups. All instances at one pinned revision
share the policy. The [per-instance pilot](backup-instances.md) uses it for
scheduling and retention. Install the schema 2 host tools before deploying
the new declarations.

Enable `services.serviceDeployment` on the host with repository, checkout and
unprivileged fetch account. Every CLI mutation runs synchronously through the
existing backup lock. Production rotation first runs and verifies a fresh targeted
backup, then checks its existing journal under that lock. The old image and backup
are the recovery pair; no manual recovery-approval flag is needed. Git is
authoritative for desired service definitions;
Incus is authoritative for deployed resources and source/image associations.
Backups escrow the exact immutable build image separately in encrypted Borg
storage; referenced images survive service-data retention. Stopped, network-fenced
roots retained during restore are recovery artifacts and are reported separately
from service discovery.
No independent deployment inventory is written. Recovery journals and archive
metadata serve different purposes and remain required.

## Runtime and acceptance

Use a dedicated unprivileged account, explicit writable paths and guarded startup.
Bind application ingress to Tailscale or loopback behind Serve; block direct
bridge/LAN/public access. Persist the Tailscale identity. No Funnel or guest SSH.
Record what the application account can access: systemd restrictions do not isolate
an agent from other processes and credentials using the same account.

Before deployment, rehearse the actual built root with synthetic state and separate
test identities. Verify application health, authentication/revocation, persistence
across root rotation, changed/removed packaged skills, backup exclusions and a
restore into new volumes. Verify database migration and rollback compatibility for
each release. The [test guide](../tests/README.md) lists shared regression coverage.

## VM persistence

VM devices explicitly use `io.bus=virtiofs`. Workloads requiring shared mmap need
an exclusive-device host declaration, followed by workload validation:

```nix
services.incusExclusiveVirtiofs.services = [
  { project = "prod"; instance = "example"; devices = [ "persist" ]; }
];
```

The wrapper adds `--allow-mmap` only for listed canonical devices. Do not use
unsafe caching, share the volume, or access its live host path while the VM runs.
Backups read immutable snapshots; restores require a stopped owner. Validate WAL,
locking, mmap/flush, fsync, permissions, ACLs/xattrs and workload performance.
Containers do not need this host opt-in.
