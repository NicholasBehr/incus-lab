#!/usr/bin/env bash
# Run as root in a fresh, disposable Paperless test guest, before enrollment.
set -euo pipefail
test -f /run/paperless-disposable-test
guest-state status
guest-state identity | jq -e '.project == "test"' >/dev/null
tailscale status --json | jq -e '(.HaveNodeKey // false) == false and .BackendState == "NeedsLogin"' >/dev/null
systemctl is-active --quiet paperless-web
test ! -e /run/paperless-url.env

# Substitute only the CLI inside the two units. Keep systemd dependencies,
# enrollment validation, generated Serve scripts and the real web server intact.
mkdir /run/paperless-fixture
cat >/run/paperless-fixture/tailscale <<'PROVIDER'
#!/run/current-system/sw/bin/bash
set -eu
case "$1" in
  status)
    printf '{"HaveNodeKey":true,"BackendState":"Running","Self":{"Online":true,"DNSName":"%s.fixture.ts.net.","Tags":["tag:paperless"]}}\n' "$(< /proc/sys/kernel/hostname)"
    ;;
  up) ;;
  serve)
    # Even the first Serve command must wait for the restarted web worker.
    /run/current-system/sw/bin/curl -fsS --max-time 5 -o /dev/null \
      -H "Host: $(< /proc/sys/kernel/hostname).fixture.ts.net" \
      -H 'X-Forwarded-Proto: https' http://127.0.0.1:8000/ || exit 1
    echo "$*" >>/run/paperless-fixture/routes
    ;;
  *) exit 1 ;;
esac
PROVIDER
chmod 0755 /run/paperless-fixture/tailscale
cli=$(readlink -f "$(command -v tailscale)")
for unit in service-tailscale-activate service-tailscale-serve; do
  mkdir -p "/run/systemd/system/$unit.service.d"
  printf '[Service]\nBindReadOnlyPaths=/run/paperless-fixture/tailscale:%s\n' "$cli" \
    >"/run/systemd/system/$unit.service.d/fixture.conf"
done
systemctl daemon-reload
systemctl restart service-tailscale-activate service-tailscale-serve
systemctl is-active --quiet service-tailscale-serve
fqdn="$(hostname).fixture.ts.net"
grep -Fx "PAPERLESS_URL=https://$fqdn" /run/paperless-url.env
diff -u - /run/paperless-fixture/routes <<'ROUTES'
serve reset
serve --bg --https=443 --set-path=/ http://127.0.0.1:8000
ROUTES
curl --fail --silent --show-error \
  --max-time 10 -H "Host: $fqdn" -H 'X-Forwarded-Proto: https' -o /dev/null http://127.0.0.1:8000/
systemctl is-active --quiet paperless-web
echo 'PASS: synthetic enrollment configured Serve once and Paperless answered on the new host'
