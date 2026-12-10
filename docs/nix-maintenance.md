# Nix store maintenance

Every NixOS configuration assembled by the flake's `mkSystem` helper imports
`modules/nixos/nix-maintenance.nix`: the physical host, workshop VM, service
containers, reference container/VM and disposable test configurations. The module
is also exported as `nixosModules.nix-maintenance` for other consumers. New
configurations in this repository should use `mkSystem` to inherit the policy.

## Automatic collection

`nix-gc.timer` runs daily with up to one hour of random delay and catches up after
downtime. It invokes plain `nix-collect-garbage`, with low CPU/I/O scheduling
priority. During builds, Nix can also collect when free space in the store falls
below **1 GiB**, aiming to free **4 GiB**. T3 overrides these thresholds to **2 GiB**
and **8 GiB** because development builds need more scratch space. These are
best-effort free-space targets, not reservations or a cap on store size. Collection
stops when there is no more garbage; a large active closure or build can still
exhaust its filesystem quota.

`keep-outputs = false` lets unused outputs be collected even if their derivation
is retained. `keep-derivations = true` retains derivations for live outputs, keeping
their build metadata available. Active builds have temporary GC roots. Packages
needed after a build must have a durable root; a path copied into a text file or
an unrooted command's executable path is not a reliable retention policy.

The policy never deletes profile generations or explicit GC roots. In particular,
it does not use `--delete-old`, `--delete-older-than` or `--ignore-liveness`.
Installed/booted systems, old profile generations, rooted `result` links and
explicitly pinned artifacts remain live. Nix GC does not delete Incus images,
ZFS snapshots, Borg archives or service persistence. Retain the previous service
image and paired data recovery point through the documented recovery window.

Generation pruning is a separate operator decision after reviewing host recovery
requirements. GC deliberately cannot bound space retained by old profiles or stale
build-result links. Review and remove obsolete roots before assuming a larger
quota is necessary. Do not remove the host's recovery generations automatically.

## Inspect and diagnose

Run these in the relevant machine's operator console:

```sh
df -h /nix/store /tmp /persist
systemctl list-timers nix-gc.timer
systemctl status nix-gc.service
journalctl -u nix-gc.service
nix-store --gc --print-roots
nix-store --gc --print-dead
```

`--print-roots` and `--print-dead` inspect without collecting. To request the same
collection as the timer, the operator can run `sudo systemctl start nix-gc.service`.
Agents must not use these instructions to operate production maintenance.

In service guests, `/nix`, build scratch space and disposable caches consume the
replaceable root. Worktrees and authoritative state reside on `/persist`; files
such as project `result` symlinks there can still keep paths in the root's Nix
store live. Project build directories, download caches and arbitrary `/tmp` files
are not cleaned by Nix GC. Diagnose the full filesystem before resizing. On the
host, `/nix` has its own dataset. Host and guest `/nix` stay outside the service
backup boundary.

Configuration changes take effect after an operator updates the host or rotates
the service root. Updating the source does not run GC on existing machines.

## Verification

`checks.x86_64-linux.nix-maintenance` checks inclusion and policy across all flake
systems. `checks.x86_64-linux.nix-gc` runs the real collector against an isolated
synthetic local store in a build sandbox, checking that unused outputs disappear
while explicit recovery roots and old profile generations survive. It never
collects the builder's or production machine's real store.

References: [Nix garbage collection](https://nix.dev/manual/nix/2.31/command-ref/nix-collect-garbage.html)
and [Nix store settings](https://nix.dev/manual/nix/2.22/command-ref/conf-file).
