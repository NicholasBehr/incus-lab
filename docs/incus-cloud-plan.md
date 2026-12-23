# Implementation plan for incus-cloud

**Status** — The [installer](incus-cloud.md), [fleet CLI](fleet.md),
[host lifecycle](host-lifecycle.md) and [recovery planner](backup-host-recovery.md)
are implemented. The [Kafka pilot](kafka-pilot.md) requires operator acceptance
on Hetzner. [Offline migration](offline-migration.md) supports a read-only
preview. Fencing, ownership transfer and reverse migration remain open.
No cloud server has been provisioned.

## Outcome and scope

Run two independent Incus installations from one pinned flake. The lab must boot, deploy, back up and recover without the cloud, and vice versa. The workstation coordinates them over Tailscale. Neither host needs administrative access to the other. Loss of Kafka must never block a lifecycle operation.

Start with one manually purchased Hetzner Cloud x86_64 server in Germany, one local disk, native ZFS and unprivileged containers. Target the CPX22 with 2 vCPUs, 4 GB RAM and at least 80 GB advertised disk for the pilot. Validate actual usable bytes before purchase and installation. Kafka is the first workload. Keep the lab's existing five services in place.

Use the Hetzner Console for purchase, firewall attachment, emergency console, rescue and deletion. Use cloud-init only to launch a pinned RAM installer. Use Nix, Disko and the existing Rust tools from there. No Terraform, provider API token, permanent bootstrap key, public SSH, Incus cluster, external Volume, second broker, dashboard or automated failover in this release. A single cloud host is a single point of failure for the broker. Both sites still depend on the same backup provider.

### Decisions that apply throughout

| Area | Shared contract | Site-specific choice |
| --- | --- | --- |
| Boot | Disposable root, persistent Nix store and operational state, previous generation retained | Lab keeps Lanzaboote and four ESPs. Cloud uses the firmware and bootloader proven on the selected SKU. |
| Storage | Native Incus ZFS filesystem volumes, root and mandatory persistence on fast | Lab keeps redundant fast and bulk pools. Cloud has one fast pool and no bulk. |
| Placement | Preserve each release's deployment contract and guest name | Cloud rejects VMs, nested workloads, hardware devices, missing pools and unavailable network profiles. |
| Identity | Stable logical hostname, distinct machine enrollment, stable service UUID | Reinstallation issues new machine credentials. Migration changes placement while preserving service identity. |
| Access | Admin via Tailscale SSH with interactive sudo, Incus API on loopback behind tailnet access | Separate bridge ranges and host IDs. No lab LAN exceptions on cloud. |
| Protection | Existing per-service Borg 1.4 writer, signer, escrow, verified root and volume pair | Same Storage Box and vault initially. Distinct host profiles and per-service restricted writers. |

Hetzner documents [cloud-init, rescue and the absence of nested virtualization, Secure Boot and TPM](https://docs.hetzner.com/cloud/servers/faq/). The cloud host therefore has a different trust boundary. Do not weaken the lab's boot checks. A single ZFS device detects corruption but cannot generally repair it. Guest recovery depends on off-host copies. [Attached Volumes](https://docs.hetzner.com/cloud/volumes/overview/) are outside server snapshots and would still require Borg. Revisit them only after measuring disk pressure, replacement time and latency.

## Delivery sequence

Each phase should leave main deployable. Keep new host features opt-in. Run the repository's guest impact check before each PR and bump every affected production guest according to its actual impact. Avoid guest rebuilds for host-only changes. Keep host activation manual.

### 1. Extract the shared host platform

- Factor the common imports from `hosts/incus-lab/core.nix`, service tools, Incus preseed, ZFS reset and backup settings into `modules/nixos/incus-host/`. Keep the existing lab and workshop flake outputs. Add a host constructor in `flake.nix` taking a site module.
- Define typed Nix options for pools, project budgets, allowed profiles, bridge subnets, hardware and virtualization capabilities. Generate storage preseed, project restrictions, quotas, mount dependencies, and the host-readable capability manifest from the same values. Require fast, unique host IDs, distinct bridge ranges and valid pool references.
- Keep lab disk topology, HDD spindown, Secure Boot, radio bridge and render permissions local to the lab. Remove unconditional bulk imports, unit ordering and limits from the shared path. Preserve prod/test isolation, no default-project services and no new remote management tokens.
- Split public backup trust anchors from the per-host logical name. Reuse existing repository provenance and protocol namespaces. Avoid changing historical signatures or archive names.

**Gate** — Compare evaluated lab storage, boot, firewall, preseed, systemd and backup policy before and after extraction. Boot the lab workshop fixture. Check its container and VirtioFS VM backup/restore paths. A fast-only fixture must evaluate and boot with zero bulk references.

### 2. Define the cloud machine and prove boot locally

- Add `hosts/incus-cloud/` and `nixosConfigurations.incus-cloud`. Use a unique stable ZFS host ID, the pinned kernel/ZFS pair and the same time zone as the lab. Pin the initial state version. Match the selected firmware, virtio disk and NIC on a disposable fixture.
- Use a dedicated single-disk Disko layout with boot partitions, fast/host/root@blank, fast/host/nix, fast/host/persist and fast/incus. Reset only the disposable root. Refuse forced pool imports, missing snapshots or a missing persistence mount. Preserve Incus state, credentials, journals and Tailscale state across reboots.
- Size project limits from measured usable space. Budget for host and ZFS memory, retained Nix generations, image downloads, snapshots, a replacement volume set during restore and free-space reserve. Limit release sync to approved kinds plus required historical roots. Start with Kafka alone. Enforce capacity checks again under lock.
- Configure provider-specific IPv4, IPv6, DNS and routes from validated, nonsecret installation facts. Do not assume lab DHCP or router advertisements work. See [Hetzner primary IP configuration](https://docs.hetzner.com/cloud/servers/primary-ips/primary-ip-configuration/). Block guest access to provider metadata, link-local management endpoints and unrelated networks while allowing required discovery and networking protocols. Test both address families.
- Keep the [provider firewall](https://docs.hetzner.com/cloud/firewalls/faq/) attached from creation with no public administration or application ports. Verify outbound tailnet connectivity, relay fallback and actual Borg/Kafka throughput before considering any transport exception. Review existing Tailscale grants, including tag:t3 access to every tag:incus-host. Avoid unintentionally granting access to the new Incus API.

**Gate** — Boot twice. A root sentinel disappears, persistent sentinels and node identity survive, and Incus starts only after fast is ready. Reject an unsupported guest before download or escrow. Verify fail-closed boot with missing storage and test console rescue.

### 3. Build a secret-free installer

- Generate a pinned x86_64 [NixOS kexec installer](https://github.com/nix-community/nixos-images) with Disko, ZFS tools, a console wizard and the reviewed target configuration. Prefer a self-contained closure if it fits. Otherwise fetch from a trusted signed cache and verify the complete closure before disk changes. Measure peak RAM and download size.
- Build on Linux CI. Publish immutable, revision-specific artifacts and a signed manifest binding target, revision, architecture, bytes and digest. The workstation independently verifies the manifest against a pinned release key before rendering cloud-init. Keep an offline copy for recovery. Never fetch a floating latest release or trust a checksum obtained only alongside the download.
- Proposed `deploy host bootstrap incus-cloud --revision REV` prints paste-ready cloud-init on stdout and review information on stderr. Keep it small. Include no passwords, private keys, Tailscale tokens or vault references. Validate syntax and provider size limits. Debian downloads and checks the artifact before extraction, then boots it in RAM. Disable ordinary SSH in both installer and final system. The provider firewall covers the initial Debian boot.
- The RAM wizard displays host, revision, disk identity, capacity and existing signatures. Allow only the expected single local system disk. Reject ambiguous disks, attached data devices, existing ZFS, prior installs or unexpected filesystems. Distinguish the expected Debian bootstrap partitions from a blank disk. Require explicit confirmation at the provider console before erasing Debian. On failure stay in rescue and never automatically retry formatting.
- Install into the mounted target. Set the admin password at the console without echo, persist only its protected hash at the path required by the base module and verify it before reboot. Do not log credentials. On first installed boot, use the existing Tailscale enrollment integration from the console. Confirm the assigned tag, destination, machine identity, admin login, sudo and denied root login before declaring readiness. No installer tailnet identity is needed.
- If kexec fails, document a console/rescue path using the same verified installer and disk checks. Validate that path on the provider before relying on it.

**Gate** — Exercise Debian cloud-init through kexec, installation and reboot in a disposable VM. Test corrupt artifacts, wrong target, network loss, interrupted installation, extra disk, replay and console cancellation. Prove the installed system boots without cloud-init. Provider firmware, networking and console behavior remain separate acceptance gates.

### 4. Add fleet selection to the existing Rust CLI

- Extend `packages/service-manager` with one resolver for deploy and backup. Keep `--profile FILE` and the current single-host default working. Add `-H/--host`, canonical names and explicit aliases. Host-local execution stays local. Reject conflicting selectors and mismatched relay, logical host or machine identity.
- Add a versioned workstation inventory referencing independent profiles. Replace the fixed 1Password document name for new profiles with a host-qualified name. Preserve the existing lab document. Escrow formatted JSON with independent readback, signed placement history and a tested clean-workstation import. Prevent collisions among profiles, caches, evidence and jobs.
- Fan out read-only queries with bounded concurrency, deadlines, stable ordering, host columns and structured partial errors. Serialize interactive authentication prompts. Scope jobs by host and ID. Require a destination for creation in a fleet. Resolve a named mutation only when placement is unambiguous and verified. Require explicit scope for batch mutations. Never reroute when a host is unreachable.
- Apply host capabilities in create, sync, upgrade, restore and migration planning. Validate again on the host against live resources and the pinned release under the lifecycle lock. Preserve service-defined policies without overrides.

**Gate** — Test two hosts, duplicate names, an offline host, stale placement, wrong profile, disappearing capacity and interrupted sudo. Existing lab commands and JSON consumers keep working. A cloud plan for Immich must explain the missing Intel device. A Kafka plan must pass when capacity permits.

### 5. Implement host setup and guarded upgrades

- Proposed `deploy host setup NAME` checks the expected machine, creates the reviewed checkout, enrolls GitHub access, validates the backup profile and verifies system health. Keep privileged provider and vault credentials on the workstation. Enable capture timers only after enrollment and recovery checks.
- Add `deploy hosts`, `deploy host doctor NAME`, `deploy host upgrade NAME --plan`, `deploy host generations NAME` and `deploy host rollback NAME --plan`. Show current and target revisions, configuration changes, storage and boot checks, service impact, downtime and recovery path.
- Build the exact reviewed revision outside the lock. Recheck host generation, pending work, backup freshness and available space under the existing lifecycle lock. Coordinate timers and jobs, retain the previous generation and persist the operation ID across reboot. Avoid restarting the lock owner during activation. Validate release compatibility with the workstation.
- For reversible userspace changes, arm a host-local rollback timer before temporary activation. Require an independent reconnect and health checks before committing. For boot changes, stage a generation and require an explicit reboot with console recovery available. Record incomplete operations for reconciliation. Never assume a timer survives a failed boot.
- Block automatic rollback across incompatible Incus database migrations, ZFS feature changes or persistent data migrations. Never run Disko during an update. Preserve the [lab boot procedure](host-operations.md). Update one host at a time.

**Gate** — Inject loss of SSH, failed activation, bad network policy, interrupted reboot and stale lifecycle markers. Prove rollback for reversible changes and console recovery for a bad generation. Verify guest identity, mounts, timers and backups after reconnect.

### 6. Prove recovery without host backups

- Extend [blank-host recovery](backup-host-recovery.md) with a workstation-led `deploy host recover NAME --plan`. Inventory logical host, active service IDs, placement, release revisions, dependencies, signed evidence and missing protection. Keep retired instances separate. Flag disabled backups and external state as unrecoverable through Borg.
- Keep independent access to the provider account, MFA recovery, 1Password Emergency Kit, Git history, flake inputs or recoverable closures, installer, public trust, signed placement records, credentials and recovery instructions independently available. Document reissuance for Tailscale, GitHub and publisher certificates. The old host, local caches and workstation filesystem must be dispensable.
- Fence the previous machine, revoke its writers and obsolete node credentials, then install a clean replacement with the same logical host name and fresh machine identity. Verify the replacement independently. Use the existing signed recovery flow and newly restricted writers. Restore exact image and volume pairs in dependency order. Validate guest tailnet identities, application checks, first fresh backups and scheduled operation before closing recovery.
- Keep per-host worker limits and staggered windows within the shared account's measured connection budget. Detect provider saturation and retry with bounded backoff. A host must never receive the other host's writers.

**Gate** — Destroy the disposable source and workstation state. Recover onto a different disk and IP using only independent inputs. Compare application data and identities, test writer revocation, prove the next scheduled point and measure time to restore. Report actual data loss relative to the last verified point.

### 7. Pilot Kafka on Hetzner

- Operator creates a disposable server with the firewall attached and pastes reviewed user data. Record firmware, disk IDs, networking, kexec support, console recovery, reboot behavior and resource use. Repeat a clean rebuild before accepting production. Keep provider testing separate from restricted local Incus tests.
- Follow [Kafka provisioning](kafka.md) for a fresh service after checking for an existing deployment. If already active elsewhere, defer cutover until phase 8. Confirm DNS, TLS SAN, independent client credentials, topic policy and persistent KRaft identity. Keep the CA key offline.
- Enable the two publishers independently. Verify all seven topics, host and guest attribution, freshness, expired samples, broker outages and recovery. Measure traffic, disk growth, retention, fsync latency, backup pause, restart and restore time. Verify a cloud outage leaves lab operations functional. Document the monitoring blind spot when the broker is down.
- Run an isolated Borg restore drill, observe a scheduled capture and inspect the first full verification. Keep destructive maintenance disabled until evidence and capacity gates pass. No production action by the test agent.

**Gate** — Record an operator acceptance report with versions, timings, capacity, known gaps and recovery steps. No public application ingress, stale writer access or runtime dependency on lab-local infrastructure.

### 8. Add offline migration as a separate release

Migration is optional for the initial cloud launch. Start with Borg-based transfer. Defer live migration, direct ZFS replication and automatic failover.

1. Proposed `deploy migrate NAME --from lab --to cloud --plan` checks both hosts, capacity, release, profiles, dependencies, service UUID, name conflicts, repository lineage and estimated downtime. Require a verified rollback point.
2. Reserve the destination without starting it. Record a signed transfer ID, source and destination identities, placement generation and phase in durable state on both hosts and independently on the workstation. Serialize transfers and acquire host locks in stable order. Revalidate each transition.
3. Gracefully stop and persistently fence the source, including autostart and network access across reboot. Capture all volumes while stopped. The normal resume-after-snapshot path is unsafe here. Verify the final remote pair and bind its exact IDs to the transfer.
4. Revoke the source writer and prove absence before authorizing a destination writer. Extend signed enrollment, archive validation, evidence and recovery to recognize a specific approved predecessor. Preserve historical host attribution, service ID and repository. Never globally relax host checks.
5. Restore into independent volumes while fenced. Validate exact root, volume markers and guest identity. Commit a single signed ownership transition before enabling destination networking. Recheck fencing, start, check health, capture a verified destination point and update escrow. Keep the old instance fenced until explicit retirement.
6. Before destination writes, cancellation may return ownership through a verified reverse handoff. After writes, require a reverse migration or explicit paired recovery with a data-loss review. On uncertain ownership keep both sides fenced. Never infer fencing from a timeout.

**Gate** — Interrupt every phase, reboot each side, lose the workstation, replay a stale transfer and simulate a network partition. Demonstrate no concurrent active identities or writers, recovery of pre-move points and a successful reverse migration.

## Verification and release record

Use the installed incus-test skill and its restricted test remote for disposable labs. Use synthetic identities, local Borg servers and isolated nested host fixtures. Never use actual production projects, credentials or data. Run large builds sequentially under the repository memory limits. Record exact checks, resource peaks, failure injections, recovery outcomes and cleanup for each PR. Mark simulated provider and identity integrations explicitly.

First deliver phases 1–3 locally. Run a disposable provider boot trial as soon as the installer is ready, before relying on its firmware or network assumptions. Then complete phases 4–6 and gate production Kafka on phase 7. Phase 8 can ship independently. Before any live rollout, document the reviewed revision, expected disruption, rollback boundary, operator decisions and remaining single points of failure.
