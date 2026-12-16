#!/usr/bin/env bash
# Run as root inside the disposable guest after initializing both volumes.
set -euo pipefail

guest-state identity | jq -e '.project == "test"' >/dev/null
guest-state status
mode=${1:?usage: nextcloud-smoke.sh seed|verify}
case "$mode" in
    seed|verify) ;;
    *) exit 2 ;;
esac

for service in nginx phpfpm-nextcloud postgresql redis-nextcloud redis-nextcloud-office \
    rabbitmq nextcloud-office-docservice nextcloud-office-converter nextcloud-office-drain; do
    systemctl is-active --quiet "$service"
done

nextcloud=http://127.0.0.1:8080
office=http://127.0.0.1:8081
curl -fsS "$nextcloud/status.php" | jq -e '.installed and .maintenance == false and .versionstring == "35.0.4"'
test -s /persist-data/nextcloud/.ncdata
curl -fsS "$office/healthcheck" | jq -e '. == true'
curl -fsS "$nextcloud/office/healthcheck" | jq -e '. == true'
curl -fsS -o /dev/null "$office/web-apps/apps/api/documents/api.js"
curl -fsS -o /dev/null "$nextcloud/office/web-apps/apps/api/documents/api.js"
curl -fsS -o /dev/null "$office/sdkjs/slide/themes/themes.js"
test "$(curl -sS -o /dev/null -w '%{http_code}' "$office/internal/cluster/inactive")" = 403
test "$(curl -sS -o /dev/null -w '%{http_code}' "$nextcloud/office/internal/cluster/inactive")" = 403

bridge=$(timeout 20 bash -c '
    until ip -4 -json address show dev eth0 | jq -er ".[0].addr_info[0].local"; do
        sleep 1
    done
')
for port in 443 8443 8080 8081 8000 5432 5672 6380; do
    # The child shell expands the positional parameters.
    # shellcheck disable=SC2016
    if timeout 2 bash -c 'exec 3<>"/dev/tcp/$1/$2"' _ "$bridge" "$port" 2>/dev/null; then
        echo "Unexpected bridge listener on port $port" >&2
        exit 1
    fi
done

# Use a synthetic hostname for loopback tests of the canonical HTTPS URLs.
install -d -m 0755 /run/nextcloud-identity
if [ ! -e /run/nextcloud-identity/fqdn ]; then
    printf '%s\n' nextcloud-smoke.example.ts.net > /run/nextcloud-identity/fqdn
fi
fqdn=$(cat /run/nextcloud-identity/fqdn)
test "$(nextcloud-occ config:system:get overwrite.cli.url)" = "https://$fqdn"
redirect=$(curl -fsS -o /dev/null -w '%{redirect_url}' -H "Host: $fqdn" \
    "$nextcloud/office/web-apps/apps/documenteditor/main/index.html")
[[ "$redirect" == "https://$fqdn/office/"*"/web-apps/apps/documenteditor/main/index.html" ]]
nextcloud-occ eurooffice:documentserver --check

umask 077
proof=/persist/nextcloud-smoke-password
netrc=$(mktemp)
trap 'rm -f "$netrc"' EXIT
user="nextcloud-smoke"
if [ "$mode" = seed ] && [ ! -e "$proof" ]; then
    OC_PASS=$(head -c 32 /dev/urandom | base64) # Synthetic fixture account only.
    export OC_PASS
    nextcloud-occ user:add --password-from-env "$user"
    printf '%s\n' "$OC_PASS" > "$proof"
    unset OC_PASS
fi
printf 'machine 127.0.0.1 login %s password %s\n' "$user" "$(cat "$proof")" > "$netrc"
dav="$nextcloud/remote.php/dav/files/$user/nextcloud-smoke.txt"
payload='Synthetic Nextcloud persistence fixture'
if [ "$mode" = seed ]; then
    printf '%s' "$payload" | curl -fsS --netrc-file "$netrc" --upload-file - "$dav"
fi
test "$(curl -fsS --netrc-file "$netrc" "$dav")" = "$payload"
test -f "/persist-data/nextcloud/$user/files/nextcloud-smoke.txt"

curl -fsS -X POST "$nextcloud/index.php/login/v2" -H "Host: $fqdn" |
    jq -e --arg prefix "https://$fqdn/" '(.login | startswith($prefix)) and (.poll.endpoint | startswith($prefix))'

echo "PASS: guarded stack, Office health, bridge isolation, WebDAV and HTTPS client login ($mode)"
