"""Local-only Kafka administration and a bounded, read-only readiness check."""

import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time


from confluent_kafka import KafkaException
from confluent_kafka.admin import (
    AclBinding,
    AclBindingFilter,
    AclOperation,
    AclPermissionType,
    AdminClient,
    AlterConfigOpType,
    ConfigEntry,
    ConfigResource,
    NewTopic,
    ResourcePatternType,
    ResourceType,
    ScramCredentialInfo,
    ScramMechanism,
    UserScramCredentialUpsertion,
)

admin = AdminClient({"bootstrap.servers": "127.0.0.1:19092"})
with open(sys.argv[1]) as definition:
    topics = json.load(definition)
host_slots = {"incus-lab-a", "incus-lab-b"}
github_slots = {"github-release-a", "github-release-b"}
writers = host_slots | github_slots
read_topics = {
    "incus." + name + ".v1"
    for name in (
        "health",
        "backup",
        "storage",
        "operations",
        "resources",
        "inventory",
        "deployment",
    )
} | {"github.releases.v1"}


def host_writer(user):
    return user in host_slots or bool(re.fullmatch(r"publish-[0-9a-f]{32}-[ab]", user))


def observer(user):
    return bool(re.fullmatch(r"observe-[a-z0-9][a-z0-9-]{0,62}-[ab]", user))


release = "github.releases.v1"
mechanism = ScramMechanism.SCRAM_SHA_512
hostname = Path("/persist/kafka/hostname")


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


def credentials():
    users = admin.describe_user_scram_credentials(request_timeout=5).result()
    for user, entry in users.items():
        info = entry.scram_credential_infos
        if (
            (user not in github_slots and not host_writer(user) and not observer(user))
            or len(info) != 1
            or info[0].mechanism != mechanism
            or info[0].iterations < 8192
        ):
            raise SystemExit("unexpected Kafka credential")
    return set(users)


policy_file = Path("/persist/kafka-access/policies.json")


def bounds(identity):
    if identity == "github-release":
        return {release: "w"}
    if observer(identity + "-a"):
        return dict.fromkeys(read_topics, "r")
    if host_writer(identity + "-a"):
        return {name: "r" if name == release else "rw" for name in read_topics}
    raise SystemExit("unknown Kafka identity")


def preset(identity):
    return {
        name: "w" if modes == "rw" else modes
        for name, modes in bounds(identity).items()
    }


def valid_policy(identity, policy):
    allowed = bounds(identity)
    if not isinstance(policy, dict) or any(
        mode not in ("r", "w", "rw") or not set(mode) <= set(allowed.get(name, ""))
        for name, mode in policy.items()
    ):
        raise SystemExit("invalid Kafka topic policy")
    return policy


policies = json.loads(policy_file.read_text()) if policy_file.exists() else {}
for identity, policy in policies.items():
    valid_policy(identity, policy)


def access(user):
    if user == "CN=incus-publisher":
        return {name: "w" for name in topics if name != release}
    identity = user[:-2]
    return policies.get(identity, preset(identity))


def grants(users, maximum=False):
    def rights(user):
        if maximum and user != "CN=incus-publisher":
            return bounds(user[:-2])
        return access(user)

    return {
        AclBinding(
            ResourceType.TOPIC,
            name,
            ResourcePatternType.LITERAL,
            "User:" + user,
            "*",
            AclOperation.READ if op == "r" else AclOperation.WRITE,
            AclPermissionType.ALLOW,
        )
        for user in users
        for name, mode in rights(user).items()
        for op in mode
    }


def edit():
    users = authorized()
    identities = sorted(
        {u[:-2] for u in credentials()}
        | set(policies)
        | {"github-release", "incus-lab"}
    )
    request = json.load(sys.stdin)
    if request is None:
        print(
            json.dumps(
                {
                    i: {"current": access(i + "-a"), "allowed": bounds(i)}
                    for i in identities
                }
            )
        )
        return
    identity = request["identity"]
    if identity not in identities or request["previous"] != access(identity + "-a"):
        raise SystemExit("unknown identity or stale policy")
    desired = request["desired"]
    policies[identity] = valid_policy(identity, desired)
    with tempfile.NamedTemporaryFile(
        mode="w", dir=policy_file.parent, delete=False
    ) as stage:
        json.dump(policies, stage, indent=2, sort_keys=True)
        stage.write("\n")
        stage.flush()
        os.fchmod(stage.fileno(), 0o644)
        os.fsync(stage.fileno())
    os.replace(stage.name, policy_file)
    fd = os.open(policy_file.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)
    update_acls(users)
    if not desired:
        for u in credentials() & {identity + "-a", identity + "-b"}:
            set_password(u, secrets.token_hex(32).encode())
    authorized()
    print("true")


def managed_acls():
    query = AclBindingFilter(
        ResourceType.ANY,
        None,
        ResourcePatternType.ANY,
        None,
        None,
        AclOperation.ANY,
        AclPermissionType.ANY,
    )
    current = set(admin.describe_acls(query, request_timeout=5).result())
    clients = {
        a.principal.removeprefix("User:")
        for a in current
        if observer(a.principal.removeprefix("User:"))
        or host_writer(a.principal.removeprefix("User:"))
    }
    if current - grants(writers | clients | {"CN=incus-publisher"}, maximum=True):
        raise SystemExit("unexpected Kafka ACL")
    return current


def update_acls(users):
    current = managed_acls()
    expected = grants(users)
    if current != expected:
        # Only retire grants that this broker owns, including the 1.x role.
        extra = current - expected
        if extra:
            remove = [
                AclBindingFilter(
                    a.restype,
                    a.name,
                    a.resource_pattern_type,
                    a.principal,
                    a.host,
                    a.operation,
                    a.permission_type,
                )
                for a in extra
            ]
            for result in admin.delete_acls(remove, request_timeout=10).values():
                result.result()
        if expected - current:
            for result in admin.create_acls(
                list(expected - current), request_timeout=10
            ).values():
                result.result()

    # The controller can acknowledge before its metadata reaches the broker.
    for _ in range(20):
        if managed_acls() == expected:
            return
        time.sleep(0.1)
    raise SystemExit("publisher ACL mismatch")


def authorized(migrate=False):
    # ACLs select live slots. An inactive slot may have a randomized verifier.
    current = managed_acls()
    users = {acl.principal.removeprefix("User:") for acl in current}
    # Add release reads only for a complete 2.0 publisher grant. Never
    # repair a partial grant or bless unknown principals during migration.
    if migrate and current != grants(users):
        if (
            policies
            or not users <= writers | {"CN=incus-publisher"}
            or current != {acl for acl in grants(users) if acl.name != release}
        ):
            raise SystemExit("incomplete publisher ACLs")
        if not users <= credentials():
            raise SystemExit("publisher credential mismatch")
        update_acls(users)
        current = managed_acls()
    if migrate and "CN=incus-publisher" in users:
        users.remove("CN=incus-publisher")
        update_acls(users)
        current = managed_acls()
    if current != grants(users) or not users <= credentials():
        raise SystemExit("publisher credential or ACL mismatch")
    return users


def set_password(user, password):
    change = UserScramCredentialUpsertion(
        user, ScramCredentialInfo(mechanism, 8192), password
    )
    admin.alter_user_scram_credentials([change], request_timeout=10)[user].result()


def broker_name():
    state = json.loads(
        subprocess.check_output(["tailscale", "status", "--json"], timeout=10)
    )
    peer = state.get("Self") or {}
    name = peer.get("DNSName", "").removesuffix(".")
    if (
        state.get("BackendState") != "Running"
        or peer.get("Online") is not True
        or "tag:kafka" not in (peer.get("Tags") or [])
        or len(name) > 64
        or not re.fullmatch(
            r"kafka(?:-[0-9]+)?[.][a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?[.]ts[.]net", name
        )
    ):
        raise SystemExit("Expected an online Kafka Tailscale identity with tag:kafka")
    return name


def advertise(host):
    if host == "--loopback":
        identity = json.loads(subprocess.check_output(["guest-state", "identity"]))
        if identity["project"] != "test" or hostname.exists():
            raise SystemExit("loopback setup requires an isolated test guest")
        return
    if broker_name() != host:
        raise SystemExit("broker identity mismatch")
    if hostname.exists():
        if hostname.read_text().strip() != host:
            raise SystemExit("unexpected broker name change")
    else:
        with tempfile.NamedTemporaryFile(dir=hostname.parent, delete=False) as stage:
            stage.write(host.encode() + b"\n")
        path = Path(stage.name)
        path.chmod(0o644)
        path.replace(hostname)
        subprocess.run(["systemctl", "restart", "kafka", "kafka-topics"], check=True)


def enroll(command, user, *args):
    if (
        user not in github_slots and not host_writer(user) and not observer(user)
    ) or command not in {"apply", "check", "probe", "revoke"}:
        raise SystemExit("unsupported publisher or operation")
    if len(args) != int(command == "apply"):
        raise SystemExit("expected apply USER HOST or check|probe|revoke USER")
    if command in {"apply", "probe"}:
        password = sys.stdin.buffer.read(130).removesuffix(b"\n")
        if not re.fullmatch(b"[!-~]{32,128}", password):
            raise SystemExit("invalid SCRAM password")
    if command == "probe":
        config = {
            "bootstrap.servers": "127.0.0.1:19093",
            "security.protocol": "SASL_PLAINTEXT",
            "sasl.mechanism": "SCRAM-SHA-512",
            "sasl.username": user,
            "sasl.password": password.decode(),
            "topic.metadata.refresh.interval.ms": -1,
        }
        expected = set(access(user))
        # The broker advertises the external TLS name. Retry from a fresh
        # loopback bootstrap if librdkafka already switched to that endpoint.
        for attempt in range(3):
            try:
                visible = AdminClient(config).list_topics(timeout=4).topics
                if expected and expected <= visible.keys():
                    return
            except KafkaException:
                pass
        raise SystemExit("credential or broker access unavailable")
    if command == "apply":
        if args[0] == "--loopback":
            advertise(args[0])
        elif hostname.read_text().strip() != args[0]:
            raise SystemExit("unexpected Kafka address")
        users = authorized()
        if not access(user):
            raise SystemExit("Kafka enrollment disabled")
        set_password(user, password)
        update_acls(users | {user})
        if user[:-2] in policies and user not in github_slots:
            print(json.dumps(access(user), separators=(",", ":")))
    if command == "revoke":
        # KAFKA-20774 can discard the surviving user's verifier on replay
        # after REMOVE. Fence existing sessions first, then overwrite the
        # retired slot with a fresh random password that nobody retains.
        update_acls(authorized() - {user})
        if user in credentials():
            set_password(user, secrets.token_hex(32).encode())
    users = authorized()
    if (user in users) != (command != "revoke"):
        raise SystemExit("publisher credential mismatch")


if sys.argv[2] == "enroll":
    if sys.argv[3:] == ["status"]:
        if not hostname.exists() or hostname.read_text().strip() != broker_name():
            raise SystemExit("broker: enrollment needed")
        subprocess.run(
            ["systemctl", "is-active", "--quiet", "service-tailscale-serve"], check=True
        )
        print("broker: ready")
    elif sys.argv[3:] == ["enroll"] or (
        len(sys.argv) == 5 and sys.argv[3] == "bootstrap"
    ):
        if sys.argv[-1] == "--loopback":
            raise SystemExit("require the broker DNS name")
        advertise(sys.argv[4] if len(sys.argv) == 5 else broker_name())
        subprocess.run(["systemctl", "start", "service-tailscale-serve"], check=True)
        subprocess.run(
            ["systemctl", "is-active", "--quiet", "service-tailscale-serve"], check=True
        )
    elif sys.argv[3:] == ["policy"]:
        edit()
    elif sys.argv[3:] == ["retire-github"]:
        for user in authorized() & github_slots:
            enroll("revoke", user)
    else:
        enroll(*sys.argv[3:])
    sys.exit(0)
if sys.argv[2] == "apply":
    reconcile()
    authorized(migrate=True)
else:
    authorized()
metadata = admin.list_topics(timeout=5).topics
for name in topics:
    topic = metadata.get(name)
    if topic is None or topic.error or set(topic.partitions) != {0}:
        raise SystemExit(f"missing or invalid topic {name}")
    part = topic.partitions[0]
    if part.error or part.leader != 1 or part.replicas != [1] or part.isrs != [1]:
        raise SystemExit(f"topic unavailable {name}")
