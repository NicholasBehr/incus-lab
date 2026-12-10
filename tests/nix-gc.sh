#!/usr/bin/env bash
# Invoked in a Nix build sandbox. Never collect the machine's real store.
set -euo pipefail
lab_root=$(mktemp -d)
export NIX_REMOTE="local?root=$lab_root"
export NIX_CONF_DIR="$lab_root/conf"
export NIX_CONFIG=$'build-users-group =\ngc-reserved-space = 0\nkeep-outputs = false\nkeep-derivations = true'
mkdir -p "$NIX_CONF_DIR" "$lab_root/nix/var/nix/profiles" "$lab_root/nix/var/nix/gcroots"
printf 'unrooted synthetic build output\n' >"$lab_root/dead"
printf 'explicitly pinned recovery artifact\n' >"$lab_root/pinned"
printf 'old system generation fixture\n' >"$lab_root/generation"
dead_path=$(nix-store --add "$lab_root/dead")
pinned_path=$(nix-store --add "$lab_root/pinned")
generation_path=$(nix-store --add "$lab_root/generation")
nix-store --add-root "$lab_root/nix/var/nix/gcroots/recovery" --realise "$pinned_path"
# A non-current generation must survive plain collection as well as the current one.
ln -s "$generation_path" "$lab_root/nix/var/nix/profiles/system-1-link"
ln -s "$pinned_path" "$lab_root/nix/var/nix/profiles/system-2-link"
ln -s system-2-link "$lab_root/nix/var/nix/profiles/system"
nix-collect-garbage
if nix-store --check-validity "$dead_path"; then
  echo 'unrooted output was not collected' >&2
  exit 1
fi
nix-store --check-validity "$pinned_path" "$generation_path"
test -L "$lab_root/nix/var/nix/profiles/system-1-link"
test -L "$lab_root/nix/var/nix/gcroots/recovery"
echo 'PASS: isolated GC collects unused paths and preserves recovery roots and old profile generations'
