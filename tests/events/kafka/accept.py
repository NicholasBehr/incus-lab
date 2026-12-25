"""Run locally in the disposable broker after the real Rust publisher drains."""

import json
import sys
import time
from collections import Counter

from confluent_kafka import Consumer, TopicPartition
from confluent_kafka.admin import (
    AclBindingFilter,
    AclOperation,
    AclPermissionType,
    AdminClient,
    ConfigResource,
    ResourcePatternType,
    ResourceType,
)

bootstrap = {"bootstrap.servers": "127.0.0.1:19092"}
host = "backup-guests-lab"
topics = {
    f"incus.{t}.v1": t
    for t in (
        "health",
        "resources",
        "backup",
        "storage",
        "operations",
        "deployment",
        "inventory",
    )
}
admin = AdminClient(bootstrap)
resources = [ConfigResource(ResourceType.TOPIC, topic) for topic in topics]
for resource, future in admin.describe_configs(resources, request_timeout=10).items():
    config = future.result()
    metrics = topics[resource.name] == "resources"
    for key, expected in {
        "cleanup.policy": "delete" if metrics else "compact",
        "retention.ms": "604800000" if metrics else "-1",
        "retention.bytes": "2147483648" if metrics else "-1",
        "segment.bytes": "16777216",
        "segment.ms": "3600000",
    }.items():
        actual = config[key].value
        assert actual == expected, (resource.name, key, actual, expected)
all_acls = AclBindingFilter(
    ResourceType.ANY,
    None,
    ResourcePatternType.ANY,
    None,
    None,
    AclOperation.ANY,
    AclPermissionType.ANY,
)
acls = admin.describe_acls(all_acls, request_timeout=10).result()
assert len(acls) == 8 and {a.name for a in acls} == set(topics) | {"github.releases.v1"}, acls
for acl in acls:
    assert (
        acl.restype == ResourceType.TOPIC
        and acl.resource_pattern_type == ResourcePatternType.LITERAL
    ), acl
    assert acl.principal == "User:incus-lab-a" and acl.host == "*", acl
    assert (
        acl.operation == (AclOperation.READ if acl.name == "github.releases.v1" else AclOperation.WRITE)
        and acl.permission_type == AclPermissionType.ALLOW
    ), acl
print("PASS retention, bounded segments and exact producer ACLs")

consumer = Consumer({**bootstrap, "group.id": "accept", "enable.auto.commit": False})
counts = Counter()
try:
    partitions = [TopicPartition(name, 0) for name in topics]
    ends = {}
    for p in partitions:
        p.offset, ends[p.topic] = consumer.get_watermark_offsets(p, timeout=6)
        print(p.topic, "offsets", p.offset, ends[p.topic])
    consumer.assign(partitions)
    deadline = time.monotonic() + 20
    pending = {p.topic for p in partitions if ends[p.topic] > p.offset}
    while pending and time.monotonic() < deadline:
        message = consumer.poll(1)
        if message is None:
            continue
        assert not message.error(), message.error()
        topic = message.topic()
        if message.offset() + 1 >= ends[topic]:
            pending.discard(topic)
        raw = message.value()
        if raw is None:
            assert topics[topic] in {"backup", "deployment", "health"}
            assert message.key().startswith(f"{host}/guest/".encode())
            continue
        assert 0 < len(raw) <= 524288
        event = json.loads(raw)
        subject = event["subject"]
        assert event["schema"] == 1 and event["source"] == host
        assert subject == "host" or subject.startswith(("guest/", "pool/"))
        assert message.key() == f"{host}/{subject}".encode()
        assert event["valid_for_seconds"] == {"health": 120, "operations": 40}.get(
            topics[topic], 180
        )
        assert isinstance(event["data"], dict)
        assert b"DO_NOT_FORWARD" not in raw
        if len(sys.argv) > 2:
            assert not int(sys.argv[2]) <= event["observed_at_ms"] < int(sys.argv[1]), (
                "outage sample replayed"
            )
        if len(sys.argv) > 1 and event["observed_at_ms"] < int(sys.argv[1]):
            continue
        counts[topic] += 1
        if topics[topic] == "inventory":
            assert {i["name"] for i in event["data"]["instances"]} >= {
                "hostlab-app",
                "hostlab-db",
            }
        if topics[topic] == "storage":
            assert event["data"]["size_bytes"] > 0
        if topics[topic] == "operations":
            assert "active" in event["data"]["backup"]
        if (
            topics[topic] == "health"
            and event["data"].get("name") == "hostlab-app"
            and len(sys.argv) > 1
        ):
            assert event["data"]["status"] == "healthy"
    print("Observations", dict(counts))
    assert not pending, pending
    assert set(counts) == set(topics), counts
finally:
    consumer.close()
print("PASS state envelope, keys and all seven topics")
