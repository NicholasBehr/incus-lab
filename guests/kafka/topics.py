"""Local-only Kafka administration and a bounded, read-only readiness check."""

import json
import sys

from confluent_kafka.admin import (
    AclBinding,
    AclOperation,
    AclPermissionType,
    AdminClient,
    AlterConfigOpType,
    ConfigEntry,
    ConfigResource,
    NewTopic,
    ResourcePatternType,
    ResourceType,
)

admin = AdminClient({"bootstrap.servers": "127.0.0.1:19092"})
with open(sys.argv[1]) as definition:
    topics = json.load(definition)
apply = sys.argv[2] == "apply"


def reconcile():
    existing = admin.list_topics(timeout=10).topics
    missing = [
        NewTopic(name, 1, 1, config=config)
        for name, config in topics.items()
        if name not in existing
    ]
    if missing:
        for result in admin.create_topics(missing, request_timeout=10).values():
            result.result()
    changes = []
    targets = [ConfigResource(ResourceType.TOPIC, name) for name in topics]
    for resource, response in admin.describe_configs(
        targets, request_timeout=10
    ).items():
        current = response.result()
        for key, value in topics[resource.name].items():
            if current[key].value != value:
                resource.add_incremental_config(
                    ConfigEntry(key, value, incremental_operation=AlterConfigOpType.SET)
                )
        if resource.incremental_configs:
            changes.append(resource)
    if changes:
        for result in admin.incremental_alter_configs(
            changes, request_timeout=10
        ).values():
            result.result()
    grants = [
        AclBinding(
            ResourceType.TOPIC,
            name,
            ResourcePatternType.LITERAL,
            "User:CN=incus-publisher",
            "*",
            AclOperation.WRITE,
            AclPermissionType.ALLOW,
        )
        for name in topics
    ]
    for result in admin.create_acls(grants, request_timeout=10).values():
        result.result()


if apply:
    reconcile()
metadata = admin.list_topics(timeout=5).topics
for name in topics:
    topic = metadata.get(name)
    if topic is None or topic.error or set(topic.partitions) != {0}:
        raise SystemExit(f"missing or invalid topic {name}")
    part = topic.partitions[0]
    if part.error or part.leader != 1 or part.replicas != [1] or part.isrs != [1]:
        raise SystemExit(f"topic unavailable {name}")
