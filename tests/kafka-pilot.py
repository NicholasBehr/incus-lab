"""Read-only cloud pilot check. Run on the Kafka guest, via stdin if preferred."""

import argparse
import json
import shutil
import sys
import time
from pathlib import Path

TTL = {
    "health": 120,
    "operations": 40,
    "resources": 180,
    "backup": 180,
    "deployment": 180,
    "inventory": 180,
    "storage": 180,
}
TOPICS = {f"incus.{kind}.v1": kind for kind in TTL}
CLOUD = "incus-cloud"
LAB = "incus-lab"


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def policy(kind):
    metrics = kind == "resources"
    return {
        "cleanup.policy": "delete" if metrics else "compact",
        "retention.ms": "604800000" if metrics else "-1",
        "retention.bytes": "2147483648" if metrics else "-1",
        "segment.bytes": "16777216",
        "segment.ms": "3600000",
        "max.compaction.lag.ms": "86400000",
    }


def check_broker(admin, cluster_id):
    from confluent_kafka.admin import (
        AclBindingFilter,
        AclOperation,
        AclPermissionType,
        ConfigResource,
        ResourcePatternType,
        ResourceType,
    )

    metadata = admin.list_topics(timeout=6)
    require(metadata.cluster_id == cluster_id, "unexpected Kafka cluster ID")
    targets = []
    for name in TOPICS:
        topic = metadata.topics.get(name)
        require(topic and not topic.error and set(topic.partitions) == {0}, name)
        p = topic.partitions[0]
        require(not p.error and p.leader == 1 and p.isrs == p.replicas == [1], name)
        targets.append(ConfigResource(ResourceType.TOPIC, name))
    for key, future in admin.describe_configs(targets, request_timeout=6).items():
        config = future.result()
        for prop, expected in policy(TOPICS[key.name]).items():
            require(config[prop].value == expected, f"{key.name} {prop} mismatch")
    query = AclBindingFilter(
        ResourceType.ANY,
        None,
        ResourcePatternType.ANY,
        None,
        None,
        AclOperation.ANY,
        AclPermissionType.ANY,
    )
    acls = admin.describe_acls(query, request_timeout=6).result()
    # Dedicated pilot only. Flag extra grants for review, never modify them.
    require(
        len(acls) == 7 and {acl.name for acl in acls} == set(TOPICS),
        "unexpected ACL set",
    )
    for acl in acls:
        require(
            acl.restype == ResourceType.TOPIC
            and acl.resource_pattern_type == ResourcePatternType.LITERAL
            and acl.principal == "User:CN=incus-publisher"
            and acl.host == "*"
            and acl.operation == AclOperation.WRITE
            and acl.permission_type == AclPermissionType.ALLOW,
            "unexpected ACL",
        )


def tail(consumer, report):
    from confluent_kafka import KafkaError, TopicPartition

    partitions = [TopicPartition(name, 0) for name in TOPICS]
    ends = {}
    report["offsets"] = {}
    for p in partitions:
        low, high = consumer.get_watermark_offsets(p, timeout=5)
        require(high > low >= 0, f"{p.topic} empty")
        p.offset = max(low, high - 512)
        ends[p.topic] = high
        report["offsets"][p.topic] = {"start": p.offset, "end": high}
    consumer.assign(partitions)
    deadline = time.monotonic() + 20
    budget = 8 * 1024 * 1024
    while ends:
        require(time.monotonic() < deadline, "topic read timed out")
        msg = consumer.poll(0.5)
        if msg is None:
            continue
        topic = msg.topic()
        error = msg.error()
        eof = error and error.code() == KafkaError._PARTITION_EOF
        require(not error or eof, "Kafka read error")
        if topic not in ends:
            continue
        if msg.offset() < ends[topic] and not eof:
            key, value = msg.key(), msg.value()
            require(key and value, "empty key or payload")
            budget -= len(key) + len(value)
            require(budget >= 0, "pilot sample exceeded 8 MiB")
            yield TOPICS[topic], key, value
        if msg.offset() + (0 if eof else 1) >= ends[topic]:
            del ends[topic]
            consumer.pause([TopicPartition(topic, 0)])


def observations(records, hosts, since, now, broker_dns, report):
    latest = {}
    for kind, key, raw in records:
        require(raw and len(raw) <= 524288, f"{kind} invalid size")
        row = json.loads(raw)
        host, subject = row["source"], row["subject"]
        require(
            host in hosts and key == f"{host}/{subject}".encode(),
            f"{kind} unexpected source or key",
        )
        if kind == "storage":
            valid = subject in ("pool/fast", "pool/bulk")
        elif kind in ("inventory", "operations"):
            valid = subject == "host"
        else:
            valid = subject == "host" or subject.startswith("guest/")
        stamp = row["observed_at_ms"]
        require(
            valid
            and type(row["schema"]) is int
            and row["schema"] == 1
            and row["valid_for_seconds"] == TTL[kind]
            and type(stamp) is int
            and 0 < stamp <= now + 2000
            and isinstance(row["data"], dict),
            f"{kind} invalid envelope",
        )
        latest[host, kind, subject] = (stamp, row["data"])

    report["hosts"] = {}
    for host in hosts:
        summary = report["hosts"][host] = {"oldest_ms": {}}

        def fresh(kind, subject="host", host=host, summary=summary):
            stamp, data = latest.get((host, kind, subject), (0, None))
            require(
                stamp and stamp >= since and now - stamp < TTL[kind] * 1000,
                f"{host} {kind} {subject} missing or stale",
            )
            age = summary["oldest_ms"]
            age[kind] = max(age.get(kind, 0), now - stamp)
            return data

        members = fresh("inventory")["instances"]
        require(
            members and len({g["name"] for g in members}) == len(members),
            f"{host} empty or duplicate inventory",
        )
        summary["guests"] = len(members)
        require(fresh("health")["status"] == "healthy", f"{host} health")
        require(fresh("resources")["memory_bytes"] > 0, f"{host} memory")
        for kind in ("backup", "deployment"):
            require(fresh(kind)["available"] is True, f"{host} {kind} unavailable")
        for item in ("backup", "deploy"):
            require("active" in fresh("operations")[item], f"{host} {item} jobs")
        for pool in ["fast", "bulk"] if host == LAB else ["fast"]:
            state = fresh("storage", f"pool/{pool}")
            require(
                state["size_bytes"] > 0 and state["health"] == "ONLINE",
                f"{host} {pool} unhealthy",
            )
        brokers = [g for g in members if g["kind"] == "kafka"]
        if host == CLOUD:
            require(
                len(brokers) == 1
                and brokers[0]["name"] == "kafka"
                and brokers[0]["tailscale_dns"] == broker_dns,
                "broker identity",
            )
        else:
            require(not brokers, "unexpected second broker")
        for guest in members:
            name = guest["name"]
            for kind in ("health", "resources", "backup", "deployment"):
                data = fresh(kind, f"guest/{name}")
                require(
                    guest["id"]
                    and data["instance_id"] == guest["id"]
                    and data["name"] == name,
                    f"{host} {kind} {name} identity",
                )
                if kind == "health":
                    require(data["status"] == "healthy", f"{host} {name} unhealthy")


def main():
    from confluent_kafka import Consumer, KafkaException
    from confluent_kafka.admin import AdminClient

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cluster-id", required=True)
    parser.add_argument("--broker-dns", required=True)
    parser.add_argument("--since-ms", required=True, type=int)
    parser.add_argument("--cloud-only", action="store_true")
    args = parser.parse_args()
    config = {"bootstrap.servers": "127.0.0.1:19092", "allow.auto.create.topics": False}
    report = {
        "schema": 1,
        "pass": False,
        "since_ms": args.since_ms,
        "cluster_id": args.cluster_id,
        "broker_dns": args.broker_dns,
    }
    try:
        require(args.since_ms > 0, "invalid start")
        check_broker(AdminClient(config), args.cluster_id)
        report["persist_free_bytes"] = shutil.disk_usage("/persist/kafka").free
        require(
            Path("/persist/kafka/tls/hostname").read_text().strip() == args.broker_dns,
            "server hostname mismatch",
        )
        consumer = Consumer(
            {
                **config,
                "group.id": "incus-pilot-observer",
                "queued.max.messages.kbytes": 8192,
                "enable.auto.commit": False,
                "enable.auto.offset.store": False,
                "enable.partition.eof": True,
                "auto.offset.reset": "error",
            }
        )
        try:
            # Check freshness after all bounded reads complete.
            records = list(tail(consumer, report))
            report["checked_ms"] = time.time_ns() // 1000000
            hosts = [CLOUD] if args.cloud_only else [CLOUD, LAB]
            observations(
                records,
                hosts,
                args.since_ms,
                report["checked_ms"],
                args.broker_dns,
                report,
            )
            report["pass"] = True
        finally:
            consumer.close()
    except (KafkaException, OSError, LookupError, ValueError, TypeError) as exc:
        report["pass"] = False
        report["error"] = str(exc)
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
