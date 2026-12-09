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
`modules/nixos/service-enrollment.nix` and declare the required credentials.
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

Every guest bundles the shared Rust `service-enroll` command through
`services.serviceEnrollment`. Declare provider kind, executable, persistent state
directory, UID/GID, home and non-secret scope settings. The declaration must match
the guarded service identity and map every state directory onto `/persist`.
Never include credentials in Nix, images, arguments or logs.

For runtime identity, `service-enroll prepare` validates mounts and markers and
sets the hostname before startup. `identity` displays the resolved name/project;
`resume tailscale` restores an enrolled identity using that name and the declared
tag. The guest API supplies only local metadata; it requires no host management
credential and is hidden from the T3 service namespace.

The operator invokes `service-enroll list`, `status`, or `enroll NAME` through a
host-local Incus console. Enrollment requires a terminal and runs the provider's
native login as the declared account. It validates the volume, directory owner
and privacy before login, then checks provider status. Existing valid credentials
are retained. Client-managed state persists; the CLI and declaration rotate with
the root. The CLI has no daemon, listener or privilege grant for agents.

Providers currently cover Tailscale, Codex, GitHub CLI and Incus. The Incus
certificate must be restricted by the server to `test`; selecting a default
project is insufficient. Verification requires access to `test` and explicit
denial of `prod` and `default`. Revocation and server-side permissions remain
operator tasks. Add providers only when needed, with disposable login and root
rotation coverage. Static secret files may use systemd credentials where supported.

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
