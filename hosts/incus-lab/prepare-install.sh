#!/usr/bin/env bash
# Prepare the already-mounted bare-metal Disko target for nixos-install.
set -euo pipefail

if [[ $EUID != 0 || ! -d /sys/firmware/efi ]]; then
  echo "Run as root from the UEFI-booted installer." >&2
  exit 1
fi

target=/mnt
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
flake=path:$repo
for mount in root nix persist; do
  directory=$target/$mount
  if [[ $mount == root ]]; then
    directory=$target
  fi
  if [[ $(findmnt -rn -M "$directory" -o SOURCE) != "fast/host/$mount" ]]; then
    echo "Mount fast/host/$mount at $directory before continuing." >&2
    exit 1
  fi
done
for esp in boot boot1 boot2 boot3; do
  if ! findmnt -rn -M "$target/$esp" -t vfat >/dev/null; then
    echo "Mount the EFI partition at $target/$esp before continuing." >&2
    exit 1
  fi
done
zfs list -t snapshot fast/host/root@blank

umask 077
install -d -m 0700 "$target/persist/secrets"
nix shell --inputs-from "$flake" nixpkgs#mkpasswd -c bash -euo pipefail -c '
  file=$1/admin-password
  umask 077
  if [[ -s $file ]]; then
    candidate=$file
    echo "Enter the administrator password to verify the existing hash."
  else
    candidate=$(mktemp "$file.XXXXXX")
    trap '\''rm -f -- "$candidate"'\'' EXIT
    mkpasswd -m yescrypt > "$candidate"
    echo "Enter the same administrator password again to confirm."
  fi
  hash=$(<"$candidate")
  if [[ $hash != \$y\$* ]] || ! mkpasswd -S "${hash%\$*}" | cmp -s - "$candidate"; then
    echo "Password confirmation failed. Rerun preparation." >&2
    exit 1
  fi
  if [[ $candidate != "$file" ]]; then
    mv -T -- "$candidate" "$file"
  fi
  chmod 0600 "$file"
  echo "Administrator password verified."
' bash "$target/persist/secrets"

bundle=$target/persist/secureboot
install -d -m 0700 "$bundle"
if [[ -z $(ls -A -- "$bundle") ]]; then
  config=$(mktemp /run/host-sbctl.XXXXXX)
  trap 'rm -f -- "$config"' EXIT
  cat > "$config" <<KEYCONFIG
keydir: $bundle/keys
guid: $bundle/GUID
files_db: $bundle/files.db
bundles_db: $bundle/bundles.db
KEYCONFIG
  nix shell "$flake#sbctl" -c sbctl --config "$config" create-keys
fi

for file in GUID keys/{PK/PK,KEK/KEK,db/db}.{key,pem}; do
  if [[ ! -s $bundle/$file ]]; then
    echo "Missing $bundle/$file. Inspect or restore the key bundle before retrying." >&2
    exit 1
  fi
done
echo "Administrator hash and Secure Boot keys are ready for nixos-install."
