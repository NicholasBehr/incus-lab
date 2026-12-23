"""Offline checks. No broker, vault or production state required."""

import json
import runpy
import unittest
from pathlib import Path

pilot = runpy.run_path(str(Path(__file__).with_name("kafka-pilot.py")))
CLOUD, LAB = pilot["CLOUD"], pilot["LAB"]
DNS = "kafka.example.ts.net"
NOW = 1000000


def fixture(hosts):
    records = {}
    for host in hosts:
        name = "kafka" if host == CLOUD else "photos"
        guest = {
            "name": name,
            "kind": name,
            "id": host + "-instance",
            "tailscale_dns": DNS,
        }

        def add(kind, subject, host=host, **data):
            records[host, kind, subject] = {
                "schema": 1,
                "subject": subject,
                "source": host,
                "observed_at_ms": NOW - 5,
                "valid_for_seconds": pilot["TTL"][kind],
                "data": data,
            }

        add("inventory", "host", instances=[guest])
        add("operations", "host", backup={"active": []}, deploy={"active": []})
        add("resources", "host", memory_bytes=1024)
        add("health", "host", status="healthy")
        for kind in ("deployment", "backup"):
            add(kind, "host", available=True)
        for kind in ("health", "resources", "backup", "deployment"):
            add(
                kind,
                "guest/" + name,
                name=name,
                instance_id=guest["id"],
                status="healthy",
            )
        add("storage", "pool/fast", size_bytes=4096, health="ONLINE")
        if host == LAB:
            add("storage", "pool/bulk", size_bytes=4096, health="ONLINE")
    return records


def run(records, hosts=(CLOUD, LAB), since=1):
    report = {}
    stream = (
        (kind, f"{host}/{subject}".encode(), json.dumps(data).encode())
        for (host, kind, subject), data in records.items()
    )
    pilot["observations"](stream, hosts, since, NOW, DNS, report)
    return report


class PilotTests(unittest.TestCase):
    def test_fleet_and_cloud(self):
        for hosts in [(CLOUD,), (CLOUD, LAB)]:
            report = run(fixture(hosts), hosts, NOW - 10)
            self.assertEqual(set(report["hosts"]), set(hosts))
            for result in report["hosts"].values():
                self.assertEqual(len(result["oldest_ms"]), 7)
                self.assertEqual(result["guests"], 1)
        with self.assertRaisesRegex(ValueError, "stale"):
            run(fixture([CLOUD]))

    def test_freshness(self):
        for kind, ttl in pilot["TTL"].items():
            rows = fixture([CLOUD, LAB])
            target = rows[LAB, kind, "pool/fast" if kind == "storage" else "host"]
            target["observed_at_ms"] = NOW - ttl * 1000
            with self.assertRaisesRegex(ValueError, "stale"):
                run(rows)
            target["observed_at_ms"] += 1
            run(rows)
        with self.assertRaisesRegex(ValueError, "stale"):
            run(fixture([CLOUD, LAB]), since=NOW)

    def test_bad_evidence(self):
        for key, field, value in [
            ((LAB, "operations", "host"), "source", CLOUD),
            ((CLOUD, "deployment", "host"), "valid_for_seconds", 1000),
            ((CLOUD, "backup", "host"), "observed_at_ms", NOW + 6000),
            (
                (LAB, "deployment", "guest/photos"),
                "data",
                {"name": "photos", "instance_id": "old"},
            ),
            ((LAB, "backup", "host"), "data", {"available": False}),
            ((LAB, "health", "host"), "data", {"status": "degraded"}),
            (
                (CLOUD, "inventory", "host"),
                "data",
                {
                    "instances": [
                        {"name": "kafka", "kind": "kafka", "tailscale_dns": "wrong"}
                    ]
                },
            ),
        ]:
            rows = fixture([CLOUD, LAB])
            rows[key][field] = value
            with self.assertRaises(ValueError):
                run(rows)

    def test_contract(self):
        for topic, kind in pilot["TOPICS"].items():
            self.assertEqual(topic, "incus." + kind + ".v1")
            metrics = kind == "resources"
            policy = pilot["policy"](kind)
            self.assertEqual(
                policy["cleanup.policy"], "delete" if metrics else "compact"
            )
            self.assertEqual(int(policy["retention.bytes"]), 2**31 if metrics else -1)


if __name__ == "__main__":
    unittest.main()
