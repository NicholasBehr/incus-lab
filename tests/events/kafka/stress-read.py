"""Independently consume the acknowledged test batch in the disposable broker."""

import json
import sys
import time

from confluent_kafka import Consumer, TopicPartition

tombstones = sys.argv[1:] == ["tombstones"]
first_ms, size = (0, 1) if tombstones else map(int, sys.argv[1:])
topics = [
    "incus." + name + ".v1"
    for name in [
        "health",
        "resources",
        "storage",
        "backup",
        "deployment",
        "operations",
        "inventory",
    ]
]
consumer = Consumer(
    {
        "bootstrap.servers": "127.0.0.1:19092",
        "group.id": "test-readback",
        "enable.auto.commit": False,
    }
)
seen = {topic: [] for topic in topics}
try:
    partitions = [TopicPartition(t, 0) for t in topics]
    ends = {}
    for p in partitions:
        low, ends[p.topic] = consumer.get_watermark_offsets(p, timeout=6)
        p.offset = ends[p.topic] - size
        assert p.offset >= low
    consumer.assign(partitions)
    deadline = time.monotonic() + 30
    while ends and time.monotonic() < deadline:
        m = consumer.poll(1)
        if m is None:
            continue
        assert not m.error(), m.error()
        if m.offset() + 1 == ends[m.topic()]:
            del ends[m.topic()]
        if tombstones:
            deleted = m.topic().split(".")[1] in {"health", "backup", "deployment"}
            assert (m.value() is None) == deleted, m.topic()
            if deleted:
                assert m.key() == b"backup-guests-lab/guest/retired-fixture"
            continue
        row = json.loads(m.value())
        assert row["source"] == "backup-guests-lab"
        assert m.key() == f"backup-guests-lab/{row['subject']}".encode()
        seen[m.topic()].append(row["observed_at_ms"] - first_ms)
    assert not ends, ends
    if tombstones:
        print("PASS tombstones only on compacted guest topics")
    else:
        for topic, seqs in seen.items():
            assert seqs == list(range(size)), (topic, len(seqs))
        print("PASS independent partition order, keys and counts on seven topics")
finally:
    consumer.close()
