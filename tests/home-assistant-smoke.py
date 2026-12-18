#!/usr/bin/env python3
"""Actual-image API/auth/persistence rehearsal; disposable test guests only.

Run seed before a graceful stop/rebuild, then verify with the same volume.
Uses only the Python standard library and synthetic credentials.
"""
import base64
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import struct
import subprocess
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen


BASE = "http://127.0.0.1:8081"
CLIENT = BASE + "/"
PROOF = Path("/persist/home-assistant-smoke.json")
assert Path("/run/home-assistant-disposable-test").is_file(), "test marker required"
identity = json.loads(subprocess.check_output([
    "/run/current-system/sw/bin/guest-state", "identity",
]))
assert identity["project"] == "test", "test project only"
assert sys.argv[1] in ("seed", "verify")
mode = sys.argv[1]


def request(path, data=None, token=None, form=False, expected=200, method=None, headers=None):
    headers = dict(headers or {})
    if token:
        headers["Authorization"] = "Bearer " + token
    body = None
    if data is not None:
        body = (urlencode(data) if form else json.dumps(data)).encode()
        headers["Content-Type"] = (
            "application/x-www-form-urlencoded" if form else "application/json"
        )
    req = Request(BASE + path, data=body, headers=headers, method=method)
    try:
        with urlopen(req, timeout=10) as response:
            status, raw = response.status, response.read()
    except HTTPError as error:
        status, raw = error.code, error.read()
    assert status == expected, f"{path}: expected {expected}, got {status}"
    if not raw:
        return None
    try:
        return json.loads(raw)
    except json.JSONDecodeError:
        return raw.decode()


def exchange(code):
    return request("/auth/token", {
        "grant_type": "authorization_code", "code": code, "client_id": CLIENT,
    }, form=True)


def login(proof):
    flow = request("/auth/login_flow", {
        "client_id": CLIENT, "handler": ["homeassistant", None],
        "redirect_uri": CLIENT,
    })
    result = request("/auth/login_flow/" + flow["flow_id"], {
        "client_id": CLIENT, "username": proof["username"],
        "password": proof["password"],
    })
    assert result["type"] == "create_entry", "synthetic owner login failed"
    return exchange(result["result"])


def websocket(token, valid=True):
    """Exercise the actual RFC6455 upgrade and HA authentication protocol."""
    with socket.create_connection(("127.0.0.1", 8081), timeout=10) as sock:
        key = base64.b64encode(secrets.token_bytes(16)).decode()
        sock.sendall((
            "GET /api/websocket HTTP/1.1\r\nHost: 127.0.0.1:8081\r\n"
            "Upgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        ).encode())
        stream = sock.makefile("rb")
        assert b"101" in stream.readline(), "WebSocket upgrade failed"
        headers = {}
        while (line := stream.readline()) != b"\r\n":
            name, value = line.decode().split(":", 1)
            headers[name.lower()] = value.strip()
        accept = base64.b64encode(hashlib.sha1(
            (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()
        ).digest()).decode()
        assert headers["sec-websocket-accept"] == accept

        def receive():
            _, length = stream.read(2)
            if length == 126:
                length = struct.unpack("!H", stream.read(2))[0]
            elif length == 127:
                length = struct.unpack("!Q", stream.read(8))[0]
            return json.loads(stream.read(length))

        def send(message):
            payload = json.dumps(message).encode()
            size = len(payload)
            header = bytes([0x81, 0x80 | size]) if size < 126 else bytes([0x81, 0xfe]) + struct.pack("!H", size)
            mask = secrets.token_bytes(4)
            sock.sendall(header + mask + bytes(
                byte ^ mask[index % 4] for index, byte in enumerate(payload)
            ))

        assert receive()["type"] == "auth_required"
        send({"type": "auth", "access_token": token})
        assert receive()["type"] == ("auth_ok" if valid else "auth_invalid")
        if valid:
            send({"id": 1, "type": "get_config"})
            result = receive()
            assert result["success"], "authenticated WebSocket API failed"
            send({"id": 2, "type": "repairs/list_issues"})
            repairs = receive()
            assert repairs["success"], "could not read the Repairs panel"
            assert not any(
                issue["domain"] == "http" and issue["issue_id"] in {
                    "deprecated_yaml", "deprecated_yaml_import_error", "yaml_still_present_after_migration",
                }
                for issue in repairs["result"]["issues"]
            ), "HTTP YAML migration raised a repair"
            send({"id": 3, "type": "get_panels"})
            assert receive()["result"]["zigbee-admin"]["require_admin"]
            send({"id": 4, "type": "lovelace/config", "url_path": "zigbee-admin"})
            card = receive()["result"]["views"][0]["cards"][0]
            assert card["tap_action"] == {"action": "url", "url_path": "/zigbee2mqtt/"}


for _ in range(120):
    try:
        request("/api/", expected=401)
        break
    except (URLError, OSError, AssertionError):
        time.sleep(1)
else:
    raise AssertionError("Home Assistant API did not become ready")

# The local proxy must not add forwarded headers or require HA proxy trust.
http_store = json.loads(Path("/persist/home-assistant/.storage/http").read_text())["data"]
assert http_store["pending"] is None, "HTTP settings require confirmation"
assert not http_store["stable"].get("use_x_forwarded_for")
request("/api/", expected=401, headers={
    "Host": "home-assistant.example.test",
})
request("/api/", expected=400, headers={
    "X-Forwarded-For": "192.0.2.1",
    "X-Forwarded-Proto": "https",
})

# Direct bridge ingress must be unavailable, including from the guest itself.
addresses = subprocess.check_output([
    "/run/current-system/sw/bin/hostname", "-I",
], text=True).split()
assert addresses, "test guest needs a non-loopback address for the firewall check"
for address in addresses:
    for port in (8123, 1883, 8080, 8081):
        try:
            with socket.create_connection((address, port), timeout=2):
                raise AssertionError(f"port {port} exposed on the bridge")
        except OSError:
            pass
assert subprocess.run([
    "/run/current-system/sw/bin/systemctl", "is-active", "--quiet", "zigbee2mqtt",
]).returncode == 3, "physical coordinator service must stay inactive in test"
assert Path("/persist/home-assistant/configuration.yaml").is_symlink()

if mode == "seed":
    assert not PROOF.exists(), "fresh synthetic volume required"
    proof = {
        "username": "incus-fixture", "password": secrets.token_urlsafe(32),
        "since": (datetime.now(timezone.utc) - timedelta(minutes=1)).isoformat(),
        "value": secrets.token_hex(8),
    }
    result = request("/api/onboarding/users", {
        "name": "Incus synthetic fixture", "username": proof["username"],
        "password": proof["password"], "client_id": CLIENT, "language": "en",
    })
    tokens = exchange(result["auth_code"])
    request("/api/onboarding/core_config", {}, token=tokens["access_token"])
    request("/api/onboarding/analytics", {}, token=tokens["access_token"])
    request("/api/onboarding/integration", {
        "client_id": CLIENT, "redirect_uri": CLIENT,
    }, token=tokens["access_token"])
else:
    proof = json.loads(PROOF.read_text())
    assert not Path("/root/home-assistant-root-only").exists(), "root was not replaced"
    tokens = login(proof)

token = tokens["access_token"]
# The image must enroll MQTT itself. Do not start an MQTT flow from this test.
for _ in range(60):
    config = request("/api/config", token=token)
    entries = request("/api/config/config_entries/entry", token=token)
    mqtt = [entry for entry in entries if entry["domain"] == "mqtt"]
    if ({"mqtt", "mobile_app", "recorder", "config"}.issubset(config["components"])
            and len(mqtt) == 1 and mqtt[0]["state"] == "loaded"):
        break
    time.sleep(1)
else:
    raise AssertionError("expected one automatically configured, loaded MQTT entry")
assert "zha" not in config["components"]
if mode == "seed":
    proof["mqtt_entry_id"] = mqtt[0]["entry_id"]
else:
    assert mqtt[0]["entry_id"] == proof["mqtt_entry_id"], "MQTT entry was replaced"
print("PASS: automatic MQTT enrollment" if mode == "seed" else "PASS: original MQTT entry retained")

# The integration picker can list Apple TV even when its Python imports fail.
# Open the same form as the UI, then check that direct setup rejects a LAN
# address before it can attempt discovery or pairing.
flow_url = "/api/config/config_entries/flow"
apple = request(flow_url, {"handler": "apple_tv"}, token=token)
try:
    assert apple["type"] == "form" and apple["step_id"] == "user", apple["type"]
    result = request(f"{flow_url}/{apple['flow_id']}", {
        "device_input": "192.0.2.1", "explicit_airplay": True,
    }, token=token)
    assert result["errors"]["base"] == "explicit_airplay_failed", result["step_id"]
finally:
    request(f"{flow_url}/{apple['flow_id']}", token=token, method="DELETE")
print("PASS: Apple TV setup loaded and rejected a non-Tailscale direct address")

assert not {"met", "google_translate", "radio_browser", "shopping_list"}.intersection(
    entry["domain"] for entry in entries
), "onboarding installed undeclared integrations"
if mode == "seed":
    request("/api/services/mqtt/publish", {
        "topic": "homeassistant/sensor/incus_mqtt_fixture/config",
        "payload": json.dumps({
            "name": "Incus MQTT fixture", "unique_id": "incus_mqtt_fixture",
            "state_topic": "zigbee2mqtt/incus_fixture",
        }),
        "retain": True,
    }, token=token)
    request("/api/services/mqtt/publish", {
        "topic": "zigbee2mqtt/incus_fixture", "payload": proof["value"], "retain": True,
    }, token=token)
for _ in range(30):
    if any(item["entity_id"] == "sensor.incus_mqtt_fixture" and item["state"] == proof["value"]
           for item in request("/api/states", token=token)):
        break
    time.sleep(1)
else:
    raise AssertionError("MQTT discovery or retained state failed")
print("PASS: MQTT discovery and retained state")
websocket(token)
websocket("invalid-synthetic-token", valid=False)
print("PASS: loopback ingress, owner authentication, MQTT/mobile loading and WebSocket authentication")

automation = "/api/config/automation/config/incus_fixture"
if mode == "seed":
    request(automation, {
        "alias": "Incus fixture",
        "triggers": [{"trigger": "event", "event_type": "incus_synthetic_event"}],
        "actions": [{"delay": 1}],
    }, token=token)
assert request(automation, token=token)["alias"] == "Incus fixture"
for _ in range(30):
    if any(item["entity_id"] == "automation.incus_fixture"
           for item in request("/api/states", token=token)):
        break
    time.sleep(1)
else:
    raise AssertionError("UI automation did not load")
print("PASS: admin dashboard and UI automation")

if mode == "seed":
    registration = request("/api/mobile_app/registrations", {
        "app_id": "incus.fixture", "app_name": "Synthetic Companion",
        "app_version": "1", "device_name": "Disposable test phone",
        "manufacturer": "Synthetic", "model": "Fixture", "os_name": "Fixture",
        "os_version": "1",
        "device_id": "incus-smoke", "supports_encryption": False,
    }, token=token, expected=201)
    proof["webhook_id"] = registration["webhook_id"]
    for _ in range(30):
        entries = request("/api/config/config_entries/entry", token=token)
        if any(entry["domain"] == "mobile_app" and entry["state"] == "loaded" for entry in entries):
            break
        time.sleep(1)
    else:
        raise AssertionError("mobile registration did not finish loading")
    print("PASS: synthetic mobile registration loaded")
    request("/api/states/sensor.incus_fixture", {
        "state": proof["value"], "attributes": {"friendly_name": "Incus fixture"},
    }, token=token, expected=201)
    os.umask(0o077)
    PROOF.write_text(json.dumps(proof))
    Path("/root/home-assistant-root-only").write_text("must disappear after rebuild")
else:
    # The registered mobile webhook is a retained secret endpoint, not an API token.
    response = request("/api/webhook/" + proof["webhook_id"], {
        "type": "get_config",
    })
    assert "components" in response
    print("PASS: mobile registration/webhook survives root replacement")

for _ in range(30):
    history = request("/api/history/period/" + proof["since"] + "?filter_entity_id=sensor.incus_fixture", token=token)
    if history and any(item["state"] == proof["value"] for item in history[0]):
        break
    time.sleep(2)
else:
    raise AssertionError("recorder did not retain the synthetic state")

with sqlite3.connect("file:/persist/home-assistant/home-assistant_v2.db?mode=ro", uri=True) as db:
    assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
print("PASS: recorder history and SQLite integrity" + (" survive root replacement" if mode == "verify" else ""))

request("/auth/token", {
    "action": "revoke", "token": tokens["refresh_token"],
}, form=True)
request("/api/", token=token, expected=401)
print("PASS: token revocation")
