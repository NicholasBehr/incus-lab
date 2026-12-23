"""Independently consume the acknowledged test batch in the disposable broker."""

import json
import sys
import time

from confluent_kafka import Consumer, TopicPartition

tag, size = sys.argv[1:]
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
        p.offset, ends[p.topic] = consumer.get_watermark_offsets(p, timeout=6)
    consumer.assign(partitions)
    deadline = time.monotonic() + 30
    while ends and time.monotonic() < deadline:
        m = consumer.poll(1)
        if m is None:
            continue
        assert not m.error(), m.error()
        if m.offset() + 1 == ends[m.topic()]:
            del ends[m.topic()]
        row = json.loads(m.value())
        if row["data"].get("stress") == tag:
            seq = row["data"]["sequence"]
            assert m.key() == f"backup-guests-lab/guest/stress-{seq}".encode()
            seen[m.topic()].append(seq)
    assert not ends, ends
    for topic, seqs in seen.items():
        assert seqs == list(range(int(size))), (topic, len(seqs))
    print("PASS independent partition order, keys and counts on seven topics")
finally:
    consumer.close()
