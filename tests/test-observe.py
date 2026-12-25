"""Exercise the shipped observer projection, matcher and dispatch without live credentials."""

import importlib.util
import io
import json
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "observe", Path(__file__).resolve().parents[1] / "guests/t3code/observe.py"
)
o = importlib.util.module_from_spec(spec)
spec.loader.exec_module(o)
with tempfile.TemporaryDirectory() as tmp:
    o.PROJECT = Path(tmp)
    (o.PROJECT / ".git").mkdir()
    o.STORE = o.PROJECT / "events"
    o.WATCH = o.PROJECT / "watches"
    feed = sqlite3.connect(o.STORE)
    o.initialize(feed)
    start = o.now() - 800000
    db = o.watches()

    def send(topic, data, subject="host", stamp=start, source=o.SOURCE):
        o.ingest(
            feed,
            {
                "name": topic,
                "next": 2,
                "record": {
                    "source": source,
                    "topic": topic,
                    "subject": subject,
                    "time": stamp,
                    "ttl": 120,
                    "data": data,
                },
            },
        )

    def snapshot(at):
        return list(o.current(feed, at))

    send("health", {"instance_id": "old", "status": "healthy"}, "guest/app")
    assert not snapshot(start)[0]["fresh"]
    send("inventory", {"instances": [{"name": "app", "id": "old"}]})
    assert all(r["fresh"] for r in snapshot(start))
    assert not any(r["fresh"] for r in snapshot(start + 120000))
    send("inventory", {"instances": [{"name": "app", "id": "b"}]}, source="lab-b")
    send(
        "health",
        {"instance_id": "b", "status": "unhealthy"},
        "guest/app",
        source="lab-b",
    )
    assert len(snapshot(start)) == 2
    with (
        patch.object(sys, "argv", ["observe", "history", "app", "--json"]),
        patch.object(sys, "stdout", io.StringIO()) as output,
    ):
        o.main()
        history = json.loads(output.getvalue())["records"]
        assert [r["data"]["instance_id"] for r in history] == ["old"]
    assert (
        next(r for r in snapshot(start) if r["topic"] == "health")["data"]["status"]
        == "healthy"
    )
    assert (
        next(r for r in o.current(feed, start, "lab-b") if r["topic"] == "health")[
            "data"
        ]["status"]
        == "unhealthy"
    )
    send("inventory", {"instances": [{"name": "app", "id": "new"}]}, stamp=start + 5)
    assert len(snapshot(start + 5)) == 1
    send("health", None, "guest/app", start + 10)
    send("health", {"instance_id": "new", "status": "healthy"}, "guest/app", start + 9)
    assert len(snapshot(start + 12)) == 1
    with (
        patch.object(
            sys, "argv", ["observe", "watch", "backup", "--until", "completed"]
        ),
        patch.object(o, "now", return_value=start),
    ):
        o.main()
    db.close()
    db = o.watches()

    def queued():
        return db.execute(
            "SELECT count(*) FROM deliveries WHERE status='queued'"
        ).fetchone()[0]

    for i in (-1, 1, 2):
        send(
            "operations",
            {
                "backup": {
                    "latest": {
                        "state": "completed",
                        "id": str(i),
                        "finished_ms": start + i,
                    }
                }
            },
            stamp=start + 20 + i,
        )
        o.evaluate(db, snapshot(start + 30), [], start + 30, "lab-b")
        if i == 1:
            assert queued() == 0
        o.evaluate(db, snapshot(start + 30), [], start + 30)
        assert queued() == int(i > 0)
    rules = [
        {
            "name": "critical",
            "topic": "health",
            "condition": "unhealthy",
            "sustain": 300,
            "cooldown": 3600,
        }
    ]
    for i in [0, 90, 240, 330, 420, 510, 540, 600]:
        stamp = start + 1000 * i
        send("health", {"status": "unhealthy", "untrusted": "evil"}, stamp=stamp)
        o.evaluate(db, snapshot(stamp), rules, stamp)
        assert queued() == 1 + int(i >= 540)
    # A replacement guest with the same name starts its own sustain window.
    for i in range(0, 601, 60):
        stamp = start + 1000 * i + 20
        identity = "new" if i < 300 else "replacement"
        send("inventory", {"instances": [{"name": "app", "id": identity}]}, stamp=stamp)
        send(
            "health",
            {"instance_id": identity, "status": "unhealthy"},
            "guest/app",
            stamp,
        )
        o.evaluate(db, snapshot(stamp), rules, stamp)
        assert queued() == 2 + int(i == 600)
    assert o.state(
        {"fresh": True, "topic": "backup", "data": {"status": "failed"}}, "backup"
    ) == (None, None)
    first = o.now()
    with patch.object(
        subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "thread-id")
    ) as run:
        o.deliver(db, first)
        o.deliver(db, o.now())
        assert run.call_count == 1 and run.call_args.args[0][1:3] == ["thread", "start"]
        assert "evil" not in run.call_args.kwargs["input"]
    with db:
        o.queue(db, "timeout", o.now())
    with patch.object(
        subprocess, "run", side_effect=subprocess.TimeoutExpired("t3", 40)
    ) as run:
        o.deliver(db, o.now())
        o.deliver(db, o.now())
        assert run.call_count == 1
    # Two attempts so far including the timeout. Ten notices cost one attempt.
    with db:
        for i in range(41):
            o.queue(db, "notice", first + 100)
    with patch.object(
        subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "thread-id")
    ) as run:
        for i in range(5):
            o.deliver(db, first + 100 + i)
        assert run.call_count == 4 and queued() == 1
        with db:
            o.queue(db, "new", first + 3599999)
        o.deliver(db, first + 3599999)
        assert run.call_count == 4 and queued() == 1
        o.deliver(db, first + 3600000)
        assert run.call_count == 5 and queued() == 0
    print(
        "PASS inventory, expiry, tombstones, watch restart, sustained failure, cooldown and safe delivery"
    )
