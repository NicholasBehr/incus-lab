#!/bin/sh
set -eu

if [ "$(id -u)" != 996 ] || [ "${HOME:-}" != /var/lib/t3code ]; then
  echo 'Run as t3code with HOME=/var/lib/t3code.' >&2
  exit 1
fi

if ! mountpoint -q /var/lib/t3code; then
  echo 'Persistent t3code home is not mounted.' >&2
  exit 1
fi

umask 077
config_dir="$HOME/.config/incus"
enroll_dir="$config_dir/enrollment"
mkdir -p "$enroll_dir"
chmod 0700 "$config_dir" "$enroll_dir"

if incus remote list --format json | grep -q '"lab-test"'; then
  echo 'lab-test is already configured; verify it or rotate its certificate explicitly.' >&2
  exit 1
fi

if [ ! -e "$enroll_dir/client.crt" ] && [ ! -e "$enroll_dir/client.key" ]; then
  incus remote generate-certificate \
    --tls-cert "$enroll_dir/client.crt" \
    --tls-key "$enroll_dir/client.key"
fi

echo 'Use a fresh token issued on the Incus host with:' >&2
echo '  sudo incus config trust add <unique-t3-client-name> --restricted --projects test' >&2
echo 'Verify the server fingerprint and enter the token only at the prompt.' >&2

incus remote add lab-test https://incus-lab.dorper-shade.ts.net:443 \
  --project test \
  --tls-cert "$enroll_dir/client.crt" \
  --tls-key "$enroll_dir/client.key"

incus project list lab-test: >/dev/null
if incus project show lab-test:prod >/dev/null 2>&1; then
  echo 'Enrollment has production access; revoke this certificate on the host.' >&2
  exit 1
fi

rm "$enroll_dir/client.crt" "$enroll_dir/client.key"
rmdir "$enroll_dir"
echo 'Incus test remote enrolled and production access denied.'
