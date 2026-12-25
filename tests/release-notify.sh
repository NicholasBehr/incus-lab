#!/usr/bin/env bash
# Test the exact notification command with a temporary producer double.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
sed -n '/^          \[\[ "\$KAFKA_CREDENTIAL"/,$p' .github/workflows/notify.yml | sed 's/^          //' > "$work/notify"
test -s "$work/notify"
cd "$work"
mkdir -p result/bin
cat > result/bin/events <<'PRODUCER'
#!/usr/bin/env bash
set -eu
test "$#" -eq 4
test "$1" = release-publish
test "$2" = synthetic/fixture
test "$3" = "$REVISION"
test "$4" = 88
test "$KAFKA_USERNAME" = github-release-a
test "${#KAFKA_PASSWORD}" = 64
test -z "${KAFKA_CREDENTIAL:-}"
echo sent >>calls
test "$(wc -l <calls)" -ge 2
PRODUCER
chmod +x result/bin/events
export GITHUB_REPOSITORY=synthetic/fixture RUN_ID=88
REVISION=$(printf 'a%.0s' {1..64})
export REVISION
KAFKA_CREDENTIAL="github-release-a:$(printf 'b%.0s' {1..64})"
export KAFKA_CREDENTIAL
if KAFKA_CREDENTIAL="other:$REVISION" bash -euo pipefail notify >/dev/null; then exit 1; fi
test ! -f calls
bash -euo pipefail notify >/dev/null
test "$(wc -l <calls)" -eq 2
echo 'PASS notification slot validation and retry'
