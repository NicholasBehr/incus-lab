# Renew the Incus server certificate. The shared service module owns Serve.
set -euo pipefail

fqdn=$(tailscale status --json --peers=false |
  jq -er 'select(.BackendState == "Running") | .Self.DNSName | select(type == "string" and length > 0) | rtrimstr(".")')

tailscale cert --min-validity=720h \
  --cert-file="$RUNTIME_DIRECTORY/server.crt" \
  --key-file="$RUNTIME_DIRECTORY/server.key" "$fqdn"

if ! cmp -s "$RUNTIME_DIRECTORY/server.crt" /var/lib/incus/server.crt; then
  incus admin update-certificate --force-local \
    "$RUNTIME_DIRECTORY/server.crt" "$RUNTIME_DIRECTORY/server.key"
fi
