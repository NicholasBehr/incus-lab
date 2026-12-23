#!/usr/bin/env bash
# Run only on the isolated backup-lab host after preparing the synthetic services.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname) == backup-guests-lab ]]
jq -e '.broker | test("^10\\.78\\.0\\.[0-9]+:9092$")' /etc/incus-events.json >/dev/null
broker() { incus exec kafka-test --project test -- "$@" </dev/null; }
app() { incus exec hostlab-app --project prod -- "$@" </dev/null; }
units=(incus-events-{operations,health,storage,resources,inventory,backup,deployment})
bin=/run/current-system/sw/bin
app test ! -e "$bin/guest-health"
app test ! -e "$bin/tailscale"
app mkdir -p "$bin"
systemctl stop "${units[@]/%/.timer}"
cleanup(){
  app rm -f "$bin/guest-health" "$bin/tailscale" /run/test-health /run/test-dns
  broker systemctl start kafka kafka-topics
  systemctl start "${units[@]/%/.timer}"
}
trap cleanup EXIT
systemctl stop "${units[@]/%/.service}"
events doctor
app sh -c 'printf "%s\n" "#!/bin/sh" "cat /run/test-health" >"$1" && chmod +x "$1"' sh "$bin/guest-health"
app sh -c 'printf "%s\n" "#!/bin/sh" "cat /run/test-dns" >"$1" && chmod +x "$1" && echo "$2" >/run/test-dns' sh "$bin/tailscale" '{"Self":{"DNSName":"app-1.synthetic.ts.net."}}'
events sample inventory | jq -e '.data.instances | any(.name=="hostlab-app" and .tailscale_dns=="app-1.synthetic.ts.net")'
events sample backup | jq -se 'any(.data.name=="hostlab-app" and .data.last_capture>0 and .data.healthy==true)'
events sample deployment | jq -se 'any(.data.name=="hostlab-app" and .data.kind=="synthetic" and .data.action!=null)'
observe(){
  app sh -c 'echo "$1" >/run/test-health' sh "{\"status\":\"$1\",\"checks\":{\"app\":\"$1\"},\"extra\":\"DO_NOT_FORWARD\"}"
  events sample health | jq -se --arg state "$1" 'any(.subject=="guest/hostlab-app" and .data.status==$state and .data.extra==null)'
}
observe healthy
events publish
broker systemctl stop kafka
offline=$(date +%s%3N)
observe unhealthy
if events publish; then exit 1; fi
events status --json | jq -e 'length==7 and all(.result=="exit-code")'
test ! -e /var/lib/incus-events
observe healthy
broker systemctl start kafka kafka-topics
since=$(date +%s%3N)
events publish
broker bash -lc "python3 accept.py $since $offline"
echo "PASS seven fresh snapshots, outage loss, DNS identity and recovery"
