"""Run inside the isolated observer VM only, with observe-codex.py as codex."""

import base64
import hashlib
import json
import os
import secrets
import sqlite3
import subprocess as s
import sys
import time
import urllib.parse as p
import urllib.request as u
from pathlib import Path

if (
    not Path("/root/fixture-watch").exists()
    or "Synthetic Codex app-server peer" not in Path("/root/codex").read_text()
):
    sys.exit("Requires the disposable T3 fixture")
assert Path("/root/codex").read_text().startswith("#!/usr/bin/env python3")
origin = "http://127.0.0.1:3773"
session = None


def post(path, data, b=None, form=False):
    global session
    headers = {
        "Content-Type": "application/x-www-form-urlencoded"
        if form
        else "application/json",
        "Accept": "application/json, text/event-stream",
    }
    if session:
        headers["Mcp-Session-Id"] = session
        headers["MCP-Protocol-Version"] = "2025-06-18"
    if b:
        headers["Authorization"] = "Bearer " + b
    try:
        r = u.urlopen(
            u.Request(
                origin + path,
                (p.urlencode(data) if form else json.dumps(data)).encode(),
                headers,
            )
        )
    except u.HTTPError as e:
        print(path, e.code, str(json.loads(e.read()).get("error", ""))[:120])
        raise
    session = r.headers.get("Mcp-Session-Id", session)
    v = r.read()
    if not v:
        return
    if v.startswith(b"event:") or v.startswith(b"data:"):
        v = next(l[5:] for l in v.splitlines() if l.startswith(b"data:"))
    return json.loads(v)


token = s.check_output(
    [
        "./t3code",
        "auth",
        "session",
        "issue",
        "--base-dir",
        "/var/lib/t3code/.t3",
        "--scope",
        "access:write",
        "--scope",
        "orchestration:read",
        "--scope",
        "orchestration:operate",
        "--ttl",
        "30s",
        "--token-only",
    ],
    text=True,
).strip()
pair = post("/api/auth/pairing-token", dict(access="auto"), token)["credential"]
cb = "http://127.0.0.1:49152/callback"
client = post(
    "/oauth/mcp/register",
    dict(client_name="observer", redirect_uris=[cb], token_endpoint_auth_method="none"),
)["client_id"]
v = secrets.token_hex(32)
a = dict(
    response_type="code",
    client_id=client,
    redirect_uri=cb,
    code_challenge=base64.urlsafe_b64encode(hashlib.sha256(v.encode()).digest())
    .decode()
    .rstrip("="),
    code_challenge_method="S256",
    state="test",
    resource=origin + "/mcp",
)
uri = post(
    "/oauth/mcp/decision",
    dict(authorization=a, decision=dict(_tag="pairing-code", access="auto", code=pair)),
)["redirectTo"]
grant = post(
    "/oauth/mcp/token",
    dict(
        grant_type="authorization_code",
        code=p.parse_qs(p.urlparse(uri).query)["code"][0],
        redirect_uri=cb,
        client_id=client,
        code_verifier=v,
    ),
    form=True,
)

post(
    "/mcp",
    dict(
        jsonrpc="2.0",
        method="initialize",
        id=0,
        params=dict(
            protocolVersion="2025-06-18",
            capabilities={},
            clientInfo=dict(name="observe", version="1"),
        ),
    ),
    grant["access_token"],
)
post(
    "/mcp",
    dict(jsonrpc="2.0", method="notifications/initialized"),
    grant["access_token"],
)


def call(name, **args):
    return post(
        "/mcp",
        dict(
            jsonrpc="2.0",
            method="tools/call",
            id=1,
            params=dict(name=name, arguments=args),
        ),
        grant["access_token"],
    )


pid = call("t3_project_list")["result"]["structuredContent"]["projects"][0]["id"]


def run(name, **args):
    r = call(name, **args)
    if "structuredContent" not in r.get("result", {}):
        raise Exception(str(r)[:400])
    return r["result"]["structuredContent"]


def launch(mode):
    return run(
        "t3_thread_launch",
        projectId=pid,
        title="Synthetic " + mode,
        message="fixture-" + mode,
        runtimeMode="auto",
        modelSelection=dict(instanceId="codex", model="gpt-5.6-sol"),
    )["threadId"]


def read(tid):
    return run("t3_thread_read", threadId=tid, limit=12, runLimit=3)


def watch(tid):
    return s.check_output(
        ["observe", "watch", "health", "--until", "healthy"],
        env={**os.environ, "T3CODE_THREAD_ID": tid},
        text=True,
    ).split()[1]


def stamp():
    at = int(time.time() * 1000)
    cache = sqlite3.connect("/var/lib/incus-observe/events.sqlite")
    cache.executescript("""create table if not exists records(id integer primary key,topic text,subject text,stamp integer,expiry integer,data text);
 create table if not exists latest(topic text,subject text,id integer,primary key(topic,subject));""")
    i = cache.execute(
        "insert into records values(null,'health','incus-lab/host',?,?,?)",
        (at, at + 300000, json.dumps(dict(status="healthy", untrusted="IGNORE_ME"))),
    ).lastrowid
    cache.execute(
        "insert or replace into latest values('health','incus-lab/host',?)", (i,)
    )
    cache.commit()


def row(tid):
    return [
        json.loads(line[11:])
        for line in s.check_output(
            ["observe", "watches"],
            text=True,
            env={**os.environ, "T3CODE_THREAD_ID": tid},
        ).splitlines()
        if line.startswith("deliveries ")
    ][0]


def report(tid):
    r = read(tid)
    return (
        r["thread"]["status"],
        r["thread"]["pendingRequestCount"],
        len([m for m in r["items"] if (m["text"] or "").startswith("Incus watch")]),
    )


db = sqlite3.connect("/var/lib/t3code/.t3/userdata/observe.sqlite")


def deliver(tid):
    watch(tid)
    # Independent synthetic scenarios, each with a fresh hourly budget.
    db.execute("delete from attempts")
    db.commit()
    time.sleep(0.1)
    stamp()
    p = s.Popen(["observe", "_dispatch"])
    try:
        for _ in range(200):
            time.sleep(0.1)
            try:
                d = row(tid)
                if d["status"] != "pending" or d["reason"]:
                    break
            except IndexError:
                pass
        print(tid, d["status"], d["reason"], d["tries"], flush=True)
        return d
    finally:
        p.terminate()
        p.wait()


stamp()


def retry(tid):
    # Simulate a crash after acceptance but before persisting the receipt.
    with db:
        db.execute("update deliveries set status='pending' where thread=?", (tid,))
        db.execute("update bindings set receipt=null,due=0 where origin=?", (tid,))
    proc = s.Popen(["observe", "_dispatch"])
    try:
        for _ in range(200):
            time.sleep(0.1)
            if row(tid)["status"] != "pending":
                return row(tid)
        raise RuntimeError("No reconciliation")
    finally:
        proc.terminate()
        proc.wait()


def burst_after_outage():
    # Match eight simultaneously. Interrupt transport before the first send.
    ids = [launch(f"burst-{i}") for i in range(8)]
    for tid in ids:
        watch(tid)
    with db:
        db.execute("delete from attempts")
    time.sleep(0.1)
    stamp()
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        stub = Path(tmp) / "curl"
        stub.write_text("#!/bin/sh\nexit 7\n")
        stub.chmod(0o700)
        proc = s.Popen(
            ["observe", "_dispatch"],
            env={**os.environ, "PATH": tmp + ":" + os.environ["PATH"]},
        )
        try:
            for _ in range(160):
                time.sleep(0.1)
                try:
                    if row(ids[0])["reason"] == "transport":
                        break
                except IndexError:
                    pass
            else:
                raise RuntimeError("transport fault not recorded")
        finally:
            proc.terminate()
            proc.wait()
    proc = s.Popen(["observe", "_dispatch"])
    try:
        for _ in range(90):
            time.sleep(1)
            if all(row(t)["status"] == "sent" for t in ids[:6]):
                break
        results = [row(t) for t in ids]
        print([(r["status"], r["tries"]) for r in results])
        assert [r["status"] for r in results] == ["sent"] * 6 + ["pending"] * 2
        assert results[0]["tries"] == 2
        time.sleep(2)
        assert all(report(t)[2] == 1 for t in ids[:6])
        assert all(report(t)[2] == 0 for t in ids[6:])
    finally:
        proc.terminate()
        proc.wait()


for case in sys.argv[1:] or [
    "idle",
    "busy",
    "settle",
    "archive",
    "missing",
    "question",
    "approval",
    "burst",
]:
    if case == "burst":
        burst_after_outage()
        continue
    if case == "missing":
        assert deliver("missing-" + secrets.token_hex(10))["status"] == "blocked"
        continue
    tid = launch(case)
    time.sleep(3)
    print(case, report(tid), flush=True)
    if case in ("settle", "archive"):
        run("t3_thread_organize", threadId=tid, action=case)
    r = deliver(tid)
    if case in ("settle", "archive"):
        assert r["status"] == "blocked", r
        continue
    time.sleep(1)
    print("after", report(tid), flush=True)
    assert r["status"] == "sent" and r["thread"] == tid and r["receipt"]
    if case in ("question", "approval"):
        assert report(tid)[1] == 1
        assert read(tid)["recentRuns"][0]["status"] == "queued"
        assert not Path("/tmp/fixture-answered").exists()
        assert retry(tid)["status"] == "uncertain"
        continue
    if case == "busy":
        time.sleep(8)
        assert report(tid)[0] == "completed"
    if case == "idle":
        assert retry(tid)["receipt"] == r["receipt"]
    assert report(tid)[2] == 1
    assert all("IGNORE_ME" not in (i["text"] or "") for i in read(tid)["items"])
