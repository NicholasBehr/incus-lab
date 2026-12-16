#!/usr/bin/env bash
# Run inside the disposable guest after Home Assistant starts. Use the packaged
# frontend with a synthetic bridge and no Zigbee controller or production radio.
set -euo pipefail
export PATH=/run/current-system/sw/bin
test -f /run/home-assistant-disposable-test
guest-state status
guest-state identity | jq -e '.project == "test"' >/dev/null
test "$(systemctl show -p ActiveState --value zigbee2mqtt)" = inactive
export ZIGBEE2MQTT_DATA=/persist/zigbee2mqtt
cd "$ZIGBEE2MQTT_DATA"
umask 077
runuser -u zigbee2mqtt -- /nix/store/*-initialize-zigbee2mqtt
if ! test -e frontend-secret.yaml; then
    grep -A1 '^frontend:' configuration.yaml | grep -q 'enabled: false'
    # Simulate the operator's interactive enrollment without logging a token.
    python=(/nix/store/*-python3-[0-9]*[0-9]/bin/python3)
    "${python[0]}" - <<'PY'
import os
import pty
import secrets
import signal

signal.alarm(20)
pid, terminal = pty.fork()
if pid == 0:
    os.execlp("enroll-zigbee2mqtt-admin", "enroll-zigbee2mqtt-admin")
token = secrets.token_hex(32).encode() + b"\n"
for prompt in (b"characters): ", b"Confirm token: "):
    output = b""
    while prompt not in output:
        output += os.read(terminal, 4096)
    os.write(terminal, token)
assert os.waitpid(pid, 0)[1] == 0
PY
    runuser -u zigbee2mqtt -- /nix/store/*-initialize-zigbee2mqtt
fi
test "$(stat -c %a frontend-secret.yaml)" = 600
digest=$(sha256sum frontend-secret.yaml configuration.yaml)
runuser -u zigbee2mqtt -- /nix/store/*-initialize-zigbee2mqtt
test "$digest" = "$(sha256sum frontend-secret.yaml configuration.yaml)"
cd /nix/store/*-zigbee2mqtt-*/lib/node_modules/zigbee2mqtt
runuser -u zigbee2mqtt -- /nix/store/*-nodejs-[0-9]*/bin/node --input-type=commonjs <<'JS'
const assert = require("node:assert/strict");
const {Frontend} = require("./dist/extension/frontend");
const settings = require("./dist/util/settings");
require("./dist/util/logger").default.init();
const url = "http://127.0.0.1:8081/zigbee2mqtt/";
const token = settings.get().frontend.auth_token;
assert.match(token, /^[a-f0-9]{64}$/);
const frontend = new Frontend(
    {devicesIterator: () => []},
    {retainedMessages: {"zigbee2mqtt/bridge/state": {payload: '{"state":"online"}'}}},
    {}, null, {onMQTTMessagePublished() {}, onPublishEntityState() {}, removeListeners() {}}
);
function checkSocket(suffix, valid) {
    return new Promise((resolve, reject) => {
        const socket = new WebSocket(url.replace("http:", "ws:") + "api" + suffix);
        socket.onerror = () => reject(new Error("WebSocket connection failed"));
        socket.onmessage = ({data}) => {
            assert(valid);
            assert.equal(JSON.parse(data).payload.state, "online");
            socket.close(1000);
        };
        socket.onclose = ({code}) => {
            assert.equal(code, valid ? 1000 : 4401);
            resolve();
        };
    });
}
(async () => {
    await frontend.start();
    const redirect = await fetch(url.slice(0, -1), {redirect: "manual"});
    assert.equal(redirect.status, 308);
    assert.equal(redirect.headers.get("location"), "/zigbee2mqtt/");
    const page = await fetch(url);
    assert.equal(page.status, 200);
    const html = await page.text();
    const asset = html.match(/src="([^"]+\.js)"/)[1];
    const script = await fetch(new URL(asset, url));
    assert.equal(script.status, 200);
    assert.match(script.headers.get("content-type"), /javascript/);
    await checkSocket("", false);
    await checkSocket("?token=invalid", false);
    await checkSocket("?token=" + token, true);
    console.log("PASS: frontend redirect, assets, WebSocket authentication and stable token");
    await frontend.stop();
})().catch(error => { console.error(error); process.exit(1); });
JS
