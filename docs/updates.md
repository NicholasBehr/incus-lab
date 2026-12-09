# Updates

Update dependencies in a branch with `nix flake update`, run `nix flake check`,
and submit a reviewed PR. CI runs on each push and PR. Review upstream security
and migration notes; changing a pinned release or NixOS branch is explicit.
Guest releases use [Build guest and deployment](deployment.md).

## Stage a reviewed host update

Keep the checkout under `/persist`, use a clean checkout at the exact reviewed
commit, and run these from that checkout on the physical host:

```sh
git status --short
git rev-parse HEAD
nix flake check --no-update-lock-file
sudo sbctl status
sudo zpool status
for esp in /boot /boot1 /boot2 /boot3; do findmnt --mountpoint "$esp"; done
sudo nixos-rebuild boot --flake .#incus-lab --no-update-lock-file
sudo sbctl verify
```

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
