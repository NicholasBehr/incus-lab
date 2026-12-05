# T3 VM candidate

`nixosConfigurations.t3` is a dedicated NixOS VM for T3 Code. It does not
alter the Incus host configuration. The root image is replaceable; a separate
block volume on `fast`, mounted at `/persist`, holds Tailscale identity, T3
pairing and conversations, Codex credentials, and workspaces. Replacing the
root disk must never recreate or attach the same state volume to two running
VMs. A reboot does **not** reset the root; disposability is achieved by
replacing the VM from the reviewed image.
The service account has fixed UID 996 and GID 994 so it retains ownership of
the bind-mounted home across root replacements.

The service runs as `t3code`, listens only on `127.0.0.1:3773`, and is exposed
through tailnet-only Tailscale Serve on 443. Public Funnel, LAN listening,
OpenSSH and T3 Connect are disabled. The guest firewall opens Tailscale's UDP
transport port and TCP 443 only on `tailscale0`. Pairing and the Codex login are
interactive operator steps.
The T3 policy limits sessions to the native Codex provider and at most Auto
permission mode. This is one credential-bearing account: all paired clients
and T3 terminals share access to its credentials and workspaces. Tailnet
policy should grant 443 only to the intended operators and should tag this VM
`tag:t3` as described in [tailnet policy](tailscale.md).

## Build and test

On an x86_64 Linux builder with KVM, at least 6 GiB RAM, and a disk-backed
Nix build directory with at least 15 GiB free, run
`nix build .#t3-vm` and the normal `nix flake check --no-update-lock-file`.
The image output is the Incus VM
QCOW2 from NixOS's `incus-virtual-machine` module. Import it with the matching
Incus metadata tarball. Do not import an unverified download or use the host's
`vm-disko` output for this guest.
T3 v0.1.13 requires Codex 0.159 or newer, so the guest pins Codex 0.172.0
from a separate Nixpkgs input while the host keeps its existing OS pin.

The `prod` default profile requires Secure Boot, while this candidate uses the
upstream unsigned systemd-boot image. Production deployment needs a signed
boot artifact and trusted-key enrollment before using that profile. Do not
disable the profile's Secure Boot setting to promote this test artifact.

The `test` project has a 6 GiB memory allocation budget. Set a candidate to
2 CPUs and 4 GiB RAM, and ensure the rest of the project's stopped and running
instances leave room. Create a dedicated 64 GiB **block** volume on `fast`:

```sh
incus storage volume create fast t3-test-persist --type=block size=64GiB --project test
```

Before first boot, attach this volume to a disposable helper VM in `test`,
identify the disk by its Incus device identity, and format only that disk as
ext4 with label `t3-persist`. Mount it and set the filesystem root to mode
`0700`. Detach it after the helper stops. Check the device path against the
Incus attachment before running `mkfs.ext4`; a wrong path destroys unrelated
data. The VM intentionally fails to boot without this labeled volume.

Import the reviewed image into `test`, create a new VM from it on `fast`, and
attach the volume while stopped. Incus's block-volume attachment does not take
a guest path:

```sh
incus image import result/metadata.tar.xz result/root.qcow2 --alias t3-candidate --project test
incus init t3-candidate t3-test --vm --project test
incus storage volume attach fast t3-test-persist t3-test persist --project test
incus config set t3-test limits.cpu=2 limits.memory=4GiB --project test
incus start t3-test --project test
```

The example uses one state volume and one VM. Stop the candidate before moving
the volume to a replacement VM. For production, use a separately named volume
in `prod`, review the memory budget, and retain the old root image and a
quiesced backup of the volume for rollback. A volume snapshot taken while T3
or Tailscale is writing is not an application-consistent backup.

## Enroll and verify

Use an operator-only Incus console or agent session for first enrollment.
Never put auth keys, pairing links, or Codex tokens in the image, Nix store,
shell history, CI output or this repository. As root, confirm `/persist` is the
expected block volume and then enroll Tailscale interactively. Set Serve to
forward HTTPS only inside the tailnet:

```sh
tailscale up --accept-routes=false
tailscale serve --bg --https=443 http://127.0.0.1:3773
tailscale serve status
tailscale funnel status
```

The last command must show no Funnel. Create a short-lived pairing link as
`t3code` in a private interactive session; do not log its output. Authenticate
Codex under the same account. Do not grant that account access to the host
Incus API or socket.

Acceptance checks from the actual VM and an authorized client:

1. `findmnt /persist` shows the labeled volume; `findmnt /var/lib/t3code`
   shows its bind mount. `systemctl is-active t3code tailscaled` succeeds.
2. `ss -ltn` shows 3773 only on loopback. Direct LAN requests to 3773 and
   443 fail; the intended tailnet identity can reach the private HTTPS URL.
   An unauthorized tailnet identity is denied by tailnet policy. A fresh,
   unpaired client cannot create an authenticated T3 session.
3. Make an expendable workspace and complete a real Codex turn. Confirm the
   workspace and conversation survive T3 restart and VM reboot.
4. Stop the VM, detach the volume, launch a fresh root from the same reviewed
   image, attach the volume exclusively, and verify state survives replacement.
   Keep the old root stopped until the replacement is accepted.

The checked-in configuration and `test` project do not grant permission to
deploy to `prod` or change the physical host. Live results should record the
image revision, Incus project and instance, volume identity, observed checks,
and any untested boundary.

The first candidate's observations are in the [2026-12-05 test receipt](t3-vm-test-2026-12-05.md).
