set -euo pipefail
umask 077
testdir="$(mktemp -d)"
cd "$testdir"
export HOME="$testdir"
unset SSH_AUTH_SOCK SSH_AGENT_PID
ssh-keygen -q -t ed25519 -N "" -f writer
ssh-keygen -q -t ed25519 -N "" -f other
"$admin" doctor --key writer
if "$admin" doctor --agent-key writer.pub; then exit 1; fi
eval "$(ssh-agent -s)"
trap 'ssh-agent -k >/dev/null' EXIT
ssh-add writer
"$admin" doctor --agent-key writer.pub
if "$admin" doctor --agent-key other.pub; then exit 1; fi

repo=fixture-123456abcdef
printf 'restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/%s" ' "$repo" > entries
cut -d' ' -f1,2 writer.pub >> entries
ssh-keygen -e -f other.pub >> entries
"$admin" verify-entry "$repo" writer.pub < entries
ssh-keygen -e -f writer.pub >> entries
if "$admin" verify-entry "$repo" writer.pub < entries; then exit 1; fi

# Exercise the real subprocess boundary without access to a vault.
mkdir bin
printf '#!%s\n' "$(command -v python3)" > bin/op
cat >> bin/op <<'PY'
import json
from pathlib import Path
import sys

args = sys.argv[1:]
path = Path("test-item")
vault = "v" * 26
item = "i" * 26
if args == ["--version"]:
    print("test")
elif args == ["vault", "list", "--format=json"]:
    if Path("signed-out").exists():
        sys.exit("private account details")
    print("[]")
elif args == ["item", "create", "-", "--vault", vault, "--format=json"]:
    body = sys.stdin.read()
    assert body.startswith('{\n  "') and body.endswith('\n')
    data = json.loads(body)
    assert data["fields"][0]["value"].startswith('{\n  "')
    assert data["fields"][0]["type"] == "CONCEALED"
    data.update(id=item, vault={"id": vault})
    with path.open("x") as f:
        json.dump(data, f)
    print(json.dumps(data))
elif args == ["item", "get", item, "--vault", vault, "--format=json"]:
    print(path.read_text())
elif args == ["item", "delete", item, "--archive", "--vault", vault]:
    path.rename("archived")
else:
    sys.exit(2)
PY
chmod 700 bin/op
export PATH="$testdir/bin:$PATH"
touch signed-out
if "$admin" doctor --require-op 2>error; then exit 1; fi
grep -q 'op vault list' error
if grep -q 'private account details' error; then exit 1; fi
mv signed-out signed-in
"$admin" doctor --require-op
"$admin" self-test --test-vault vvvvvvvvvvvvvvvvvvvvvvvvvv
test -f archived
test ! -f test-item
