# Service architecture contract

These rules apply to every present and future Incus service in this repository.
See `docs/service-contract.md` for procedures and examples.

## Guest release versions

- Run `nix run path:.#guest-changes -- origin/main` against the current PR base before opening or updating a PR. Include a `guests/<service>/VERSION` increase for every affected production guest, including changes from shared modules and dependency pins. Rerun the check after editing the versions.
- Choose the highest applicable impact for each service across the whole PR. Version the guest and its deployment contract independently of the upstream application. Use stable `MAJOR.MINOR.PATCH` and reset lower components to zero.
  - **Major** for an incompatible change to configuration, APIs, persistent data or deployment requirements, such as a migration that prevents the previous root from reading the data.
  - **Minor** for backward-compatible functionality, such as a new optional integration.
  - **Patch** for compatible fixes, security updates and maintenance rebuilds that add no functionality.
- Explain each version choice in the PR, including operator action and recovery implications where relevant. CI checks that the version increased. Reviewers assess whether the chosen increment reflects the impact.

## Formatting before push

- Check changed Nix files with `nix run path:.#formatter.x86_64-linux -- --check path/to/file.nix` from the repository root. Omit `--check` to format those files.
- For each changed Rust package, run `cargo fmt --manifest-path packages/NAME/Cargo.toml --check`. Run the relevant checks before pushing or opening a PR.

## Development guest memory

- The T3 development guest has 4 GiB RAM and no swap. Memory exhaustion during builds has killed T3 and interrupted agent sessions. Keep builds and validation within that budget; see `docs/paperless.md` for the low-memory build procedure.
- Run large builds sequentially with `--max-jobs 1 --cores 1` (or `nix-store --realise --option max-jobs 1 --option cores 1`). Do not compile old/new release frontends or run full repository checks concurrently. Keep the Paperless frontend's one Angular worker and 1536 MiB Node heap limits.
- For large service images, evaluate derivation paths with `nix path-info --derivation` first, let that process exit, then realize the saved paths separately. Do not retain a large flake evaluator in memory during compilation. On this guest, evaluate and run flake checks individually and sequentially instead of evaluating the whole check graph in one process; report exactly which checks ran.
- Record `/sys/fs/cgroup/memory.events` and T3's restart count before heavy work. If OOM kills or T3 restarts increase, stop the build and reduce resource use before retrying. Do not repeatedly restart the same unconstrained build. Increasing the running guest's RAM or swap is an operator action, subject to the production boundary below.

## Boundaries

- Production services MUST run in `prod`, MUST be non-ephemeral, and MUST use a replaceable root. `test` resources MUST NOT use production volumes, Tailscale identities, backup credentials, repositories, or recovery journals. `default` is administrative only. Unknown project classification MUST fail closed.
- Disposable `test` instances MAY use dependent custom volumes so their storage is deleted with the instance. Production persistence MUST remain independent of instance deletion.
- Containers and VMs MUST satisfy the same storage, lifecycle, network, and backup contract. A service consists of declarative configuration, persistent volumes, and a network identity; its instance root is disposable.
- Agents MUST NOT deploy disruptive changes, stop or delete production instances, destroy production volumes or snapshots, change live networking, access production secrets, or operate a real BorgBase repository. Privileged integration tests MUST run in disposable infrastructure with synthetic credentials.
- Agent Incus credentials MUST be restricted to the `test` project. Production inspection and deployment belong to the operator; the scheduled backup runner executes locally on the host with its own Incus and ZFS access. Agent workflows MUST NOT require a production read token.
- In T3, agents managing disposable `test` guests MUST use the installed `incus-test` skill and its restricted `lab-test` remote. The local Incus socket and production `deploy-guest` workflow do not serve agent test deployments.

## Persistence and lifecycle

- Every production service MUST have an exclusive Incus-managed ZFS filesystem custom volume on `fast`, mounted at `/persist`. An optional exclusive filesystem volume on `fast` or `bulk` MUST mount at `/persist-data`. Both MUST survive instance deletion. Neither may be a raw block or ZFS block-mode volume.
- `/persist` MUST hold authoritative configuration, databases, identity, secrets, and other state that cannot be recreated. `/persist-data` MAY hold independently sized service-owned data. The root MUST NOT be the sole location of irreplaceable state.
- `/data` and other external mounts MUST remain outside service backup and SHOULD be read-only. Services MUST NOT assume their own backup protects external data. Persistent volumes MUST NOT be shared between production services; shared data belongs in separately managed external storage.
- A service MUST fail startup when a declared persistent volume is absent or incorrect. A directory-existence check alone is insufficient. Provisioning and root rotation MUST recreate mounts and preserve volume and Tailscale identity. Lifecycle operations and backups MUST use coordinated locking.
- Host lifecycle scripts MUST run synchronously through `backup-guests with-lock -- SCRIPT`. Failed or interrupted operations leave a durable marker; backup and maintenance MUST remain blocked until an operator inspects service state and explicitly resolves that operation ID. Set `user.service.revision` when a declarative revision is available and retain the matching root artifacts throughout the recovery window.
- Production roots MUST NOT have scheduled instance snapshots. Production root upgrades MUST use a pinned, reproducible service revision and automatically complete a fresh, verified off-host backup of every owned persistent volume before replacing the root. The lifecycle lock MUST protect verification of the completed backup against the current service identity and volumes. The matching previous root image MUST remain retained; this image and backup form the recovery pair without a separate operator acknowledgement. `incus rebuild` SHOULD be the normal root-rotation path when no manual instance snapshot blocks it; it MUST NOT use forced shutdown. An upgrade that changes persistent data format MUST document compatibility, the available off-host recovery point, potential data loss, and a paired root-and-data recovery path. Rollback MUST NOT automatically discard post-upgrade writes.
- VM persistence devices MUST explicitly use `io.bus=virtiofs`; silent 9p fallback is prohibited. VirtioFS ownership, ACLs, locking, mmap, fsync, database behavior, and performance MUST be validated for the workload before production use.
- VM persistence requiring mmap MUST be listed explicitly in `services.incusExclusiveVirtiofs.services`. This enables `virtiofsd --allow-mmap` only for the named canonical persistence devices. Unsafe caching is prohibited. A listed volume MUST have one guest owner, MUST NOT be mounted by another guest, and MUST NOT be read or written through its live host path while the VM runs. Backups read immutable snapshots; host-side restores require the VM to be stopped. External/shared mounts MUST NOT receive this opt-in.

## Network and backup

- Service ingress and service-to-service traffic MUST use Tailscale. LAN or public application ingress, Incus proxy application exposure, and Tailscale Funnel are prohibited. Guest firewall or binding rules MUST enforce the ingress boundary. Tailscale state MUST persist through root rotation.
- Production backup discovery MUST be restricted to `prod` and MUST reject ephemeral production instances without stopping them. It MUST include exactly `/persist`, optional `/persist-data`, and recovery metadata. It MUST exclude roots, `/data`, all other external mounts, unattached volumes, and every non-production instance.
- The unattended host-local backup runner MUST back up production service persistence only. Host `/persist`, host root, and `/nix` are outside its archive boundary.
- Every new completed service recovery point MUST reference a verified encrypted off-host copy of its exact immutable build image. Image artifacts MUST be archived separately from service persistence, verified by the Incus fingerprint, and retained while any retained recovery point references them. They MUST NOT include the mutable instance root.
- Stopped recovery instances retained by the restore CLI MAY be excluded from service capture only when explicitly marked, non-ephemeral, prevented from autostarting and fully network-fenced. A broken fence MUST fail discovery.
- Backups MUST capture all included volumes at one quiesced application recovery point, resume a previously running service before upload, encrypt off-site archives, preserve a durable recovery journal, and never publish incomplete archives. The host's Borg credential MUST be append-only and MAY perform logical pruning. Full-access maintenance and recovery credentials MUST remain separate from the host's credential; scheduled compaction MAY run at BorgBase.
- Development and CI MUST use disposable local Borg repositories or synthetic Borg servers, never production resources. Completion MUST be demonstrated with real Incus, ZFS, and Borg backup and restore tests for both containers and VirtioFS VMs. Do not claim a test passed unless it ran.
