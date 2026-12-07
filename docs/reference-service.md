# Reference service images

`examples/reference-container.nix` and `examples/reference-vm.nix` build bootable
Incus images from the locked NixOS input. Both share a minimal HTTP workload,
guard tailscaled and the application with `incusGuestPersistence`, and keep
Tailscale state on `/persist`. HTTP binds only to `127.0.0.1:8080`. The examples
use the `test` project and contain no production identity or secret.

The flake exports `reference-container-image`, `reference-container-metadata`,
`reference-vm-image` and `reference-vm-metadata`. Dispatch CI with
`stage_service_images=true` to obtain importable artifacts containing metadata,
root payload, source revision, locked inputs and SHA256 checksums. Download and
verify an artifact before importing it into `test`; retain the same bytes and
fingerprint for any later operator-controlled promotion of a production service
built by the equivalent procedure. These reference images themselves are test
workloads, not production deployments.

## Tested behavior

`tests/hostlab-reference-images.sh` boots both actual built images on the nested
NixOS host. It verifies that missing and incorrect volume markers prevent the
application from starting. It then creates an instance snapshot, confirms that
rebuild is rejected, removes that test snapshot, creates an independent custom
volume snapshot, and successfully rebuilds the root under `incus-backup
with-lock`. The root sentinel disappears while service content and synthetic
persistent identity remain. The loopback HTTP workload starts after rebuild.
Both container and VM tests passed on 2026-12-07. The VM fixture uses a 6 GiB
root disk because the generated image exceeds 4 GiB.

The same test uses the real lifecycle wrapper; a failed child leaves a durable
record requiring explicit reconciliation. The separate crash suite checks
supervisor death, failed children and incorrect reconciliation IDs. Full
container and VM archive recovery, database schema rollback and filesystem
metadata tests are described in [backup testing](backup-testing.md).

The earlier `tests/incus-reference-rebuild.sh` also passed with cached Debian
container and VM images through a restricted outer test-project certificate.
That lightweight test exercises root replacement and independent volume
snapshots without deploying the NixOS workload.

CI additionally checks the startup guard, HTTP listener, guest declarations and
host network policy. No real Tailscale identity is enrolled by these tests.
Authenticated Serve and a specific service's tailnet ACLs require a disposable
identity rehearsal before that service is deployed; do not reuse a production
identity in the lab. Workload-specific database migrations and performance
likewise belong in that service's release acceptance plan.

For setup and commands see [virtual-host testing](backup-testing.md). For the
upgrade and paired root/data recovery policy see [the service contract](service-contract.md).
