# Updates

Dependency updates are proposed weekly and on manual dispatch by
`.github/workflows/update.yml`. They build and check the candidate before opening
a PR. They do not merge, deploy, or reboot. Review upstream release/security
notes and the PR checks before merging. The Lanzaboote release remains explicitly
pinned in `flake.nix`; changing its release requires review of our multi-ESP hook.
NixOS release upgrades also require an explicit `nixpkgs.url` change: lock updates
do not move release branches. Review release support as part of update maintenance.

Enable GitHub Actions to create pull requests in the repository's Actions settings.
The job uses its short-lived `GITHUB_TOKEN` with Contents, Pull requests and Actions
write permissions. It explicitly dispatches CI on the proposed branch; no extra
bot token or Host/Prod signing secrets are needed. GitHub may separately require
approval for automatically triggered PR-event workflows. Delete the automation
branch after merging/closing its PR. An existing
unmerged proposal prevents a non-fast-forward push; the workflow never force-pushes.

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

There is no unattended host upgrade timer. Weekly update PRs need an operator to
review and apply them; urgent security fixes should be dispatched immediately.
Backups of `/persist` and guest data are outside this MVP.
