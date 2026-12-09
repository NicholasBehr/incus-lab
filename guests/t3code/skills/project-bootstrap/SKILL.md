---
name: project-bootstrap
description: Get oriented in the persistent incus-lab checkout and choose its available development tools and checks.
---

# Project bootstrap

Use this skill when starting work in the `incus-lab` repository.

The checkout and worktrees are under `~/projects` and persist across guest root
rotation. Find the current checkout, inspect its branch and working tree, and
preserve existing edits. Read `AGENTS.md` plus the relevant project docs for the
task; service requirements are maintained there, not repeated in this skill.

Git, Cargo, rustc, rustfmt and Clippy are installed in the guest. Use `nix shell`
to add ad hoc tools for a task. For the repository's full development toolset,
use its flake dev shell from the checkout root:

```sh
nix --extra-experimental-features 'nix-command flakes' develop "path:$PWD"
```

The explicit `path:` reference matters because this checkout uses SHA-256 Git
and Nix's Git reader may report `unknown object format 'sha256'`. The flake lock
provides the pinned development dependencies; `nix shell nixpkgs#PACKAGE` is
convenient for one-off tools.

For checks, start with the relevant target and consult `tests/README.md`. The
full CI entry point is `nix flake check --no-update-lock-file --print-build-logs`
on x86_64 Linux. Integration checks requiring disposable Incus/ZFS/Borg are
listed separately there.
