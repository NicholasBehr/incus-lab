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
nix develop "path:$PWD"
```

The guest enables the `nix-command` and `flakes` features. Use `nix shell
nixpkgs#PACKAGE` when you need a one-off tool without entering the project
development shell.

The explicit `path:` reference matters because this checkout uses SHA-256 Git
and Nix's Git reader may report `unknown object format 'sha256'`. The flake lock
provides the pinned development dependencies.

Before checking, format Nix files and Rust code:

```sh
nix fmt "path:$PWD"
cargo fmt --manifest-path packages/service-deploy/Cargo.toml
```

For a fast focused check of T3 guest assertions and the Rust deploy CLI, run:

```sh
nix build \
  "path:$PWD#checks.x86_64-linux.formatting" \
  "path:$PWD#checks.x86_64-linux.rust-formatting" \
  "path:$PWD#checks.x86_64-linux.service-deploy-clippy" \
  "path:$PWD#checks.x86_64-linux.t3code-guest" \
  --no-link --print-build-logs
```

The full CI entry point is `nix flake check --no-update-lock-file
--print-build-logs` on x86_64 Linux. It also runs formatting, lint and build
checks. Start with relevant targets, and consult `tests/README.md` for
integration checks requiring disposable Incus/ZFS/Borg infrastructure.
