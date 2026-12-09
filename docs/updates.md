# Updates

Update dependencies in a branch with `nix flake update`, run `nix flake check`,
and submit a reviewed PR. CI runs on PR updates and pushes to `main`. Review upstream security
and migration notes; changing a pinned release or NixOS branch is explicit.
Guest releases use [Build guest and deployment](deployment.md).

## Stage a reviewed host update

Keep the checkout at `/home/admin/incus-lab`, owned by `admin`; the host already
persists that home. Use Git as `admin` and elevate only the system operations.
Start from a clean checkout at the exact reviewed commit on the physical host:

```sh
cd /home/admin/incus-lab
git status --short
git rev-parse HEAD
nix flake check --no-update-lock-file
sudo sbctl status
sudo zpool status
for esp in /boot /boot1 /boot2 /boot3; do findmnt --mountpoint "$esp"; done
sudo nixos-rebuild boot --flake path:/home/admin/incus-lab#incus-lab --no-update-lock-file
sudo sbctl verify
```

The explicit `path:` form also supports SHA-256 Git repositories with Nix versions
whose Git backend cannot read them. Check for untracked files before building.

Require Secure Boot enabled with the intended Host certificate enrolled, healthy
pools, all four correct ESPs mounted and writable, and a successful bootloader
installation before rebooting. Lanzaboote signs locally using
`/persist/secureboot`; CI only builds the unsigned system closure. `boot` stages
the new generation without immediately replacing running services. The install
hook checks all mount identities and fails on the first ESP write failure. It
does not make four independent filesystems transactional: after any failure,
repair and rerun installation before rebooting.

Reboot deliberately when guest shutdown is arranged and local console access is
available. Verify Secure Boot, pool health, Incus, Tailscale management and denied
LAN application access after reboot. Retain the previous working signed generation
until acceptance succeeds. Firmware enrollment/key rotation remain separate,
interactive operations. Do not run Disko during ordinary updates.

There is no unattended host upgrade timer. Apply security updates deliberately.
Service backups cover declared guest persistence; host recovery material,
including signing keys, needs independent protection. See [backup](backup.md).
