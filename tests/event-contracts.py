"""Require a new topic version for incompatible changes to published wire schemas."""

import json
import subprocess
import sys
from pathlib import Path


DIRECTORY = Path("packages/event-publisher/schemas")


def compatible(old, new, path=()):
    # Generated schemas use open objects. Permit new optional fields only.
    # Requiring the same "required" array catches additions of required fields.
    if type(old) is not type(new):
        return False
    if isinstance(old, dict):
        if path[-1:] == ("properties",):
            if not old.keys() <= new.keys():
                return False
        elif old.keys() != new.keys():
            return False
        return all(compatible(v, new[k], (*path, k)) for k, v in old.items())
    if isinstance(old, list):
        return len(old) == len(new) and all(
            compatible(a, b, path) for a, b in zip(old, new)
        )
    return old == new


def test_compatibility():
    before = {"properties": {"a": {"type": "string"}}, "required": ["a"]}
    after = {"properties": {**before["properties"], "b": {}}, "required": ["a"]}
    assert compatible(before, after)
    assert not compatible(after, before)
    assert not compatible(before, {**after, "required": ["a", "b"]})
    assert not compatible(before, {**before, "properties": {"a": {"type": "number"}}})
    assert not compatible({"enum": [1]}, {"enum": [True]})
    assert not compatible({"oneOf": [before]}, {"oneOf": []})


def main(base):
    test_compatibility()
    names = subprocess.check_output(
        ["git", "ls-tree", "-r", "--name-only", base, "--", DIRECTORY], text=True
    )
    for name in names.splitlines():
        if not name.endswith(".json"):
            continue
        path = Path(name)
        old = json.loads(subprocess.check_output(["git", "show", f"{base}:{name}"]))
        if not path.is_file() or not compatible(old, json.loads(path.read_bytes())):
            raise SystemExit(f"Preserve {name} and publish a new topic version")


if __name__ == "__main__":
    main(sys.argv[1])
