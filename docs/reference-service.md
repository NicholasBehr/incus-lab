# Reference service gate

`examples/reference-container.nix` and `examples/reference-vm.nix` are minimal
NixOS guest modules. Both import the shared reference workload, guard tailscaled
and a read-only HTTP service with `incusGuestPersistence`, and keep Tailscale
state on `/persist`. The HTTP listener binds only to `127.0.0.1:8080`; a test
operator may expose it through authenticated Tailscale Serve after enrolling a
disposable `test` identity. No production identity or secret is included. The
modules are evaluated in CI; the container system and HTTP workload are also
built and tested there. They are not bootable Incus images or deployed instances.

## Live rebuild proof

The following test uses a remote whose certificate is restricted to the `test`
project. It requires cached Debian container and VM image fingerprints. Find
them with `incus image list lab-test: --format json`; select one fingerprint of
each type. Then run:

```sh
bash tests/incus-reference-rebuild.sh lab-test CONTAINER_FINGERPRINT VM_FINGERPRINT
```

The script first verifies that `test` is restricted. It creates uniquely named,
non-ephemeral instances and independent filesystem custom volumes, with the VM
using `fast` for `/persist`, `bulk` for `/persist-data`, and explicit VirtioFS.
It records data on the volumes and a sentinel on each root, stops the guest,
snapshots the owned volumes, and rebuilds from the same pinned image without
`--force`. After restarting, it checks that the root sentinel is gone, both
volume data and markers remain, and the mount guard accepts the actual mounts.
It deletes only the fixtures it created, including on failure.

The test was run on 2026-12-07 against the restricted `lab-test` remote. Both
container and VM rebuilds passed, and `fast` and `bulk` had no leftover custom
volumes from the test. This exercises rebuild and mount semantics with Debian
images. It does not prove that the NixOS modules boot as Incus images or that
Tailscale enrollment, Serve, or tailnet ingress works. Those require a separate
test with bootable NixOS images and disposable test identities.
