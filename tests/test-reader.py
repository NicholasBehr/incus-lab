"""Check connection-bound reader identity and commit/abort without a tailnet."""

import importlib.util
import json
from pathlib import Path
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "readers", Path(__file__).resolve().parents[1] / "guests/kafka/enrollment.py"
)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
peer = ("100.100.1.1", 3344)
node = {
    "Tags": ["tag:kafka-reader"],
    "StableID": "n123",
    "Addresses": ["100.100.1.1/32"],
}
with (
    patch.object(module.subprocess, "check_output") as whois,
    patch.object(module.subprocess, "run") as invoke,
    patch.object(Path, "read_text", return_value="kafka.example.ts.net"),
):
    for bad in (
        {"Tags": ["tag:t3"]},
        {"StableID": ""},
        {"Addresses": ["100.100.1.2/32"]},
    ):
        whois.return_value = json.dumps({"Node": node | bad})
        try:
            module.issue(Mock(), peer)
        except ValueError:
            pass
        else:
            raise AssertionError(bad)
        invoke.assert_not_called()
    whois.return_value = json.dumps({"Node": node})
    invoke.return_value.stdout = b""
    for ack, retire in ((b"+", "a"), (b"-", "b"), (b"", "b")):
        invoke.reset_mock()
        conn = Mock()
        conn.recv.side_effect = [b"a", ack]
        module.issue(conn, peer)
        assert whois.call_args.args[0][-1] == "100.100.1.1:3344"
        apply, revoke = [c.args[0] for c in invoke.call_args_list]
        assert apply[:2] == ["kafka-enroll", "apply"]
        assert apply[2].startswith("observe-") and apply[2].endswith("-b")
        assert revoke == ["kafka-enroll", "revoke", apply[2][:-1] + retire]
        assert (
            conn.sendall.call_args_list[0].args[0].startswith(apply[2].encode() + b" ")
        )
print("PASS reader tag, peer address, stable identity and slot retirement")

with (
    patch.object(module.subprocess, "check_output") as whois,
    patch.object(module.subprocess, "run") as invoke,
    patch.object(Path, "read_text", return_value="kafka.example.ts.net"),
):
    invoke.return_value.stdout = b""
    for tags, request in [
        (["tag:kafka-reader", "tag:kafka-publisher"], b"-"),
        (["tag:kafka-reader"], b"G"),
        (["tag:kafka-publisher"], b"G"),
        (["tag:github-release"], b"a"),
    ]:
        whois.return_value = json.dumps({"Node": node | {"Tags": tags}})
        try:
            module.issue(Mock(recv=Mock(return_value=request)), peer)
        except ValueError:
            pass
        else:
            raise AssertionError(tags)
        invoke.assert_not_called()
    for tag, name, request, ack, prefix, retirement in [
        (
            "tag:kafka-publisher",
            "incus-lab.example.ts.net.",
            b"a",
            b"+",
            "incus-lab-",
            "a",
        ),
        (
            "tag:kafka-publisher",
            "incus-second.example.ts.net.",
            b"a",
            b"-",
            "publish-",
            "b",
        ),
        ("tag:github-release", "runner", b"G", b"+", "github-release-", "a"),
        ("tag:github-release", "runner", b"G", b"", "github-release-", "a"),
    ]:
        invoke.reset_mock()
        whois.return_value = json.dumps({"Node": node | {"Tags": [tag], "Name": name}})
        module.issue(Mock(recv=Mock(side_effect=[request, ack])), peer)
        apply, revoke = [c.args[0] for c in invoke.call_args_list]
        assert apply[2].startswith(prefix)
        assert revoke == ["kafka-enroll", "revoke", apply[2][:-1] + retirement]
print(
    "PASS conflicting roles, host scoping, aborted renewal and temporary GitHub leases"
)

with (
    patch.object(module.subprocess, "check_output") as whois,
    patch.object(module.subprocess, "run") as invoke,
):
    grant = {
        "Node": node | {"Tags": []},
        "UserProfile": {"LoginName": "operator"},
        "CapMap": {"incus-lab.net/kafka-policy": [{"edit": True}]},
    }
    for forbidden in [
        grant | {"CapMap": {}},
        grant | {"UserProfile": {}},
        grant | {"Node": node | {"Tags": ["tag:kafka-publisher"]}},
        grant | {"Node": node | {"Tags": ["tag:github-release"]}},
        grant | {"Node": node | {"Tags": ["tag:kafka-reader"]}},
    ]:
        whois.return_value = json.dumps(forbidden)
        try:
            module.issue(Mock(recv=Mock(return_value=b"P")), peer)
        except ValueError:
            pass
        else:
            raise AssertionError("policy accepted")
        invoke.assert_not_called()
    whois.return_value = json.dumps(grant)
    conn = Mock(recv=Mock(return_value=b"P"))
    conn.makefile.return_value.readline.return_value = b"null\n"
    invoke.return_value.stdout = b"{}\n"
    module.issue(conn, peer)
    assert invoke.call_args.args[0] == ["kafka-enroll", "policy"]
    conn.sendall.assert_called_once_with(b"{}\n")
print("PASS editor requires an untagged user and explicit policy capability")
